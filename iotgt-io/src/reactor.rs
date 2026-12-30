//! The per-thread reactor of the io_uring driver: ring ownership, op slab,
//! park/reap loop. What it shares with any other driver is in `common.rs`.

use std::cell::{Cell, RefCell};
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::rc::Rc;

use io_uring::{IoUring, Probe, opcode, squeue, types};
use slab::Slab;

use crate::common::{
    MAX_REG_BUFS, MAX_REG_FILES, PARK_SAFETY_SECS, ProbeFn, RingConfig, SlotTable, SpinWhile,
    SqeClass, StatCells,
};
use crate::cqe::Completion;
use crate::file::{BackendFile, FileId, closed_files};
use crate::op::{OpEntry, Resources};
use crate::ops::SharedFd;
use crate::register_error::RegisterError;
use crate::sqe::ToSqe;

/// `IORING_ENTER_GETEVENTS` for the raw spin-mode enter (the io-uring crate
/// only sets it when `want > 0`, but DEFER_TASKRUN needs it to post CQEs).
const ENTER_GETEVENTS: u32 = 1;

/// `user_data` sentinel for SQEs whose CQE carries no op state
/// (e.g. ASYNC_CANCEL issued on orphaning).
const IGNORE_USER_DATA: u64 = u64::MAX;

/// Thread-local io_uring reactor.
///
/// Created via [`crate::QueueRuntime`]; ops reach it through the
/// thread-local handle. All methods are single-threaded by construction
/// (`Reactor` is neither `Send` nor `Sync`).
pub struct Reactor {
    // Field order is load-bearing: the ring must drop (and the kernel must
    // finish or cancel every in-flight op, see `Drop`) before the slab
    // frees the buffers those ops reference.
    ring: RefCell<IoUring>,
    pub(crate) slab: RefCell<Slab<OpEntry>>,
    pub(crate) stats: StatCells,
    /// Transport park-probes (`add_park_probe`), run by [`Self::park`] before
    /// each sleep. A probe drains its own completion source (e.g. an RDMA CQ)
    /// and wakes tasks; returning `true` means it produced work and the park
    /// must not sleep. Returning `false` promises the probe armed its own
    /// wakeup (an event on an fd with a registered ring op) first.
    pub(crate) park_probes: RefCell<Vec<(u64, ProbeFn, Option<SpinWhile>)>>,
    pub(crate) next_probe_id: Cell<u64>,
    /// The fixed-buffer table. Missing also if the kernel lacks
    /// `READV_FIXED`/`WRITEV_FIXED`, so a claimed slot *implies* the fixed
    /// ops are usable.
    pub(crate) bufs: SlotTable,
    /// The fixed-file table; without a slot in it, disk ops stay on the
    /// plain (non-registered) fd.
    pub(crate) files: SlotTable,
    /// Per-file memo of fixed-file registration results: each open backend
    /// file is registered at most once per reactor, and a cached error
    /// suppresses retries (`TableFull` only until a slot is released). A
    /// linear scan over a few entries beats a HashMap.
    /// [`Self::release_closed_files`] drops the entries of closed files.
    file_index_cache: RefCell<Vec<(FileId, Result<u16, RegisterError>)>>,
    /// The [`closed_files`] count up to which closed files have been
    /// released here.
    closed_files_seen: Cell<u64>,
}

impl Reactor {
    /// Build the ring and install this reactor as the thread's current one.
    ///
    /// Fails if the thread already has a live reactor.
    pub(crate) fn init(config: RingConfig) -> io::Result<Rc<Reactor>> {
        Reactor::install(|| {
            let ring = IoUring::builder()
                .setup_single_issuer()
                .setup_defer_taskrun()
                .setup_cqsize(config.cq_entries)
                .build(config.sq_entries)?;
            // Enable fixed-buffer (`READV_FIXED`/`WRITEV_FIXED`) registration
            // when the kernel supports those ops AND a sparse buffer table.
            // The whole table is reserved once here; each connection pool
            // claims one slot for its arena. On any gap there is no table;
            // the kept error is why every registration then fails.
            let mut probe = Probe::new();
            let buf_setup = ring.submitter().register_probe(&mut probe).and_then(|()| {
                if probe.is_supported(opcode::ReadvFixed::CODE)
                    && probe.is_supported(opcode::WritevFixed::CODE)
                {
                    ring.submitter()
                        .register_buffers_sparse(u32::from(MAX_REG_BUFS))
                } else {
                    Err(io::Error::from_raw_os_error(libc::EINVAL))
                }
            });
            // Reserve a sparse fixed-file table too (separate from the buffer
            // table). Backend fds register lazily into it; without it disk ops
            // stay on plain (non-registered) fds.
            let file_setup = ring
                .submitter()
                .register_files_sparse(u32::from(MAX_REG_FILES));
            Ok(Reactor {
                ring: RefCell::new(ring),
                slab: RefCell::new(Slab::with_capacity(config.cq_entries as usize)),
                stats: StatCells::default(),
                park_probes: RefCell::new(Vec::new()),
                next_probe_id: Cell::new(0),
                bufs: SlotTable::new(buf_setup, MAX_REG_BUFS),
                files: SlotTable::new(file_setup, MAX_REG_FILES),
                file_index_cache: RefCell::new(Vec::new()),
                closed_files_seen: Cell::new(closed_files()),
            })
        })
    }

    /// Reserve a slab entry, build `request`'s SQE with its key as `user_data`,
    /// and push it to the SQ ring (flushing with a submit syscall only if
    /// the ring is full). The entry keeps `resources` and `fd` until the
    /// terminal CQE. Always inlined: see `Op::submit_classed`.
    #[inline(always)]
    pub(crate) fn submit_op(
        &self,
        request: &impl ToSqe,
        resources: Resources,
        fd: Option<SharedFd>,
        class: SqeClass,
    ) -> io::Result<usize> {
        let key = {
            let mut slab = self.slab.borrow_mut();
            let entry = slab.vacant_entry();
            let key = entry.key();
            entry.insert(OpEntry::new(resources, fd));
            key
        };
        let sqe = request.sqe().user_data(key as u64);
        if let Err(err) = self.push_sqe(&sqe, class) {
            self.slab.borrow_mut().remove(key);
            return Err(err);
        }
        Ok(key)
    }

    fn push_sqe(&self, sqe: &squeue::Entry, class: SqeClass) -> io::Result<()> {
        let mut ring = self.ring.borrow_mut();
        // SAFETY: every pointer carried by the SQE refers to memory owned
        // by the corresponding slab entry (or by caller-guaranteed slot
        // memory for raw ops), which outlives the op by construction.
        unsafe {
            if ring.submission().push(sqe).is_ok() {
                self.count_sqe(class);
                return Ok(());
            }
        }
        // SQ full: flush to the kernel and retry once.
        self.stats.note_submit();
        ring.submit()?;
        // SAFETY: as above.
        unsafe {
            ring.submission()
                .push(sqe)
                .map_err(|_| io::Error::other("SQ ring full after flush"))?;
        }
        self.count_sqe(class);
        Ok(())
    }

    /// Mark an op whose future was dropped. The entry (and its resources)
    /// stays alive until the terminal CQE; a best-effort ASYNC_CANCEL
    /// nudges the kernel to produce that CQE soon.
    pub(crate) fn orphan(&self, key: usize) {
        {
            let mut slab = self.slab.borrow_mut();
            let Some(entry) = slab.get_mut(key) else {
                return;
            };
            while let Some(result) = entry.pop_result() {
                entry.discard(result);
            }
            if entry.terminated {
                slab.remove(key);
                return;
            }
            entry.orphaned = true;
            entry.waker = None;
        }
        let cancel = opcode::AsyncCancel::new(key as u64)
            .build()
            .user_data(IGNORE_USER_DATA);
        // Best effort: if the SQ is wedged the 1 s park backstop and
        // eventual completion still reclaim the entry.
        let _ = self.push_sqe(&cancel, SqeClass::Other);
    }

    /// Park the thread: submit pending SQEs and wait for at least one CQE,
    /// looping until some waker has been woken (or no ops remain).
    ///
    /// Called from Tokio's `on_thread_park`, i.e. only when no task is
    /// runnable. Every live op has registered a waker by then, so any
    /// reaped CQE translates into a wake and Tokio's own park returns
    /// immediately.
    pub(crate) fn park(&self) {
        loop {
            self.release_closed_files();
            // CQEs may already be sitting in the ring (inline completions
            // posted during an SQ-full flush): consume before sleeping.
            if self.reap() > 0 {
                return;
            }
            // Transport park-probes: drain foreign completion sources (RDMA
            // CQs) right here, at the only place this thread sleeps. A probe
            // that produced work woke its task, so return to the scheduler
            // instead of sleeping; a probe returning false has armed its own
            // wakeup, making the submit_and_wait below safe.
            if self.run_park_probes() {
                return;
            }
            if self.spin_requested() {
                // Poll mode: never sleep — spin until something wakes a waker;
                // only then may this hook return (returning without a woken
                // waker would put the thread on tokio's condvar, which nothing
                // here can wake). Each pass must enter the kernel with
                // GETEVENTS even when the SQ is empty: with DEFER_TASKRUN,
                // completions (backend IO, mailbox doorbells) are only posted
                // to the CQ by the submitter's own GETEVENTS enter — without
                // it the CQ stays empty forever and only the ibv-CQ probes
                // would ever produce work. min_complete = 0 keeps the enter
                // non-blocking; queued SQEs ride the same syscall.
                let to_submit = {
                    let mut ring = self.ring.borrow_mut();
                    let n = ring.submission().len();
                    u32::try_from(n).unwrap_or(u32::MAX)
                };
                if to_submit > 0 {
                    self.stats.note_submit();
                }
                // SAFETY: no extended-arg pointer is passed (`None`), and the
                // ring fd is live for the duration of the call.
                let _ = unsafe {
                    self.ring.borrow_mut().submitter().enter::<libc::sigset_t>(
                        to_submit,
                        0,
                        ENTER_GETEVENTS,
                        None,
                    )
                };
                std::hint::spin_loop();
                continue;
            }
            if self.slab_ref().is_empty() {
                // Nothing in flight: nothing a CQE wait could wake.
                return;
            }
            let timeout = types::Timespec::new().sec(PARK_SAFETY_SECS);
            let args = types::SubmitArgs::new().timespec(&timeout);
            StatCells::bump(&self.stats.parks);
            self.stats.note_submit();
            let res = self
                .ring
                .borrow_mut()
                .submitter()
                .submit_with_args(1, &args);
            match res {
                Ok(_) => {}
                // Benign ends to a wait, all meaning "no CQE yet": ETIME (the
                // safety timespec expired), EINTR (a signal arrived), EBUSY
                // (the CQ is full, so the kernel declined to submit -- the
                // reap below drains it). Fall through and go round again.
                Err(ref err)
                    if matches!(
                        err.raw_os_error(),
                        Some(libc::ETIME | libc::EINTR | libc::EBUSY)
                    ) => {}
                // EAGAIN is the kernel failing to allocate for the request:
                // transient memory pressure, not a broken ring, and a
                // storage target under load is the workload that provokes
                // it. Retrying is right, but unlike ETIME -- which costs a
                // PARK_SAFETY_SECS block inside the kernel first -- EAGAIN
                // returns immediately, so an unguarded retry would spin this
                // core for as long as memory stays tight. Back off first.
                // Sleeping is within park's remit: blocking the thread is
                // the whole point of the hook.
                Err(ref err) if err.raw_os_error() == Some(libc::EAGAIN) => {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                // Anything else (EBADF, EFAULT, EINVAL) means this ring is
                // unusable -- our bug, never the peer's -- and the thread
                // cannot make progress again.
                //
                // Dying here is deliberate, not an oversight. Returning is
                // not available: `add_park_probe` states the rule this hook
                // lives under -- it must not return without having woken a
                // waker, because that leaves the thread on tokio's condvar,
                // which only a ring CQE can wake, and the ring is precisely
                // what just died. The thread would hang silently with its
                // connections stalled and the host left to time out. Nor is
                // looping: the error is persistent, so that is a hot spin.
                // A panic is the only outcome that says what happened.
                Err(err) => panic!("io_uring_enter failed on a live ring: {err}"),
            }
            if self.reap() > 0 {
                return;
            }
        }
    }

    /// Drain the completion ring, routing each CQE to its slab entry.
    /// Returns the number of wakers woken.
    fn reap(&self) -> usize {
        let mut ring = self.ring.borrow_mut();
        let mut slab = self.slab.borrow_mut();
        let mut completion = ring.completion();
        completion.sync();
        let mut woken = 0;
        for cqe in &mut completion {
            StatCells::bump(&self.stats.cqes);
            let key = cqe.user_data();
            if key == IGNORE_USER_DATA {
                continue;
            }
            let Ok(key) = usize::try_from(key) else {
                debug_assert!(false, "CQE user_data out of range: {key}");
                continue;
            };
            let Some(entry) = slab.get_mut(key) else {
                debug_assert!(false, "CQE for unknown op {key}");
                continue;
            };
            let result = Completion::new(cqe.result(), cqe.flags());
            if !result.more() {
                entry.terminated = true;
            }
            if entry.orphaned {
                entry.discard(result);
                if entry.terminated {
                    slab.remove(key);
                }
                continue;
            }
            entry.push_result(result);
            if let Some(waker) = entry.waker.take() {
                waker.wake();
                woken += 1;
            }
        }
        woken
    }

    /// Pin `ptr..ptr+len` as one fixed buffer and return its table index. A
    /// returned index implies `READV_FIXED`/`WRITEV_FIXED` work, so callers
    /// treat `Ok` as "use the fixed ops".
    ///
    /// # Errors
    ///
    /// [`RegisterError::TableFull`] with every slot claimed,
    /// [`RegisterError::Refused`] with the kernel's errno if it refuses this
    /// buffer (`ENOMEM` past `RLIMIT_MEMLOCK`) or refused the table at ring
    /// setup, [`RegisterError::Unsupported`] if it lacks the ops. No slot is
    /// consumed.
    ///
    /// # Safety
    ///
    /// The kernel pins `ptr..ptr+len` and may read or write it for any op
    /// that names the returned index. The range must be valid memory that
    /// stays mapped, unmoved and not freed until
    /// [`unregister_buffer`](Self::unregister_buffer) has been called for
    /// the index and every op naming it has drained; if the index is never
    /// unregistered, until the ring closes. If a fixed read will name the
    /// index, the range must also be writable, and no Rust reference may
    /// cover the bytes the kernel writes while that op is in flight.
    pub(crate) unsafe fn register_buffer(
        &self,
        ptr: *mut u8,
        len: usize,
    ) -> Result<u16, RegisterError> {
        let iov = libc::iovec {
            iov_base: ptr.cast(),
            iov_len: len,
        };
        // SAFETY: the caller guarantees `ptr..ptr+len` stays valid and
        // unmoved until the slot is cleared in `unregister_buffer`, after
        // the reactor has drained in-flight ops that may reference it.
        self.bufs.claim(|idx| unsafe {
            self.ring
                .borrow_mut()
                .submitter()
                .register_buffers_update(u32::from(idx), &[iov], None)
        })
    }

    /// Release a fixed-buffer slot taken by [`register_buffer`](Self::register_buffer),
    /// clearing the kernel's pin and returning the index to the free list.
    /// Pass each index exactly once. An index that is out of range or
    /// already free is ignored (and trips a debug assertion), so a stray
    /// call cannot corrupt the free list.
    pub(crate) fn unregister_buffer(&self, idx: u16) {
        let stray = !self.bufs.holds(idx, MAX_REG_BUFS);
        debug_assert!(!stray, "unregister_buffer({idx}): not a registered index");
        if stray {
            return;
        }
        let empty = libc::iovec {
            iov_base: std::ptr::null_mut(),
            iov_len: 0,
        };
        // SAFETY: clearing slot `idx` with an empty iovec drops the prior pin.
        let _ = unsafe {
            self.ring.borrow_mut().submitter().register_buffers_update(
                u32::from(idx),
                &[empty],
                None,
            )
        };
        self.bufs.release(idx);
    }

    /// Claim a fixed-file slot for `fd` and return its table index. Mirrors
    /// [`register_buffer`](Self::register_buffer), errors included.
    fn register_file(&self, fd: RawFd) -> Result<u16, RegisterError> {
        self.files.claim(|idx| {
            self.ring
                .borrow_mut()
                .submitter()
                .register_files_update(u32::from(idx), &[fd])
                .map(drop)
        })
    }

    /// Fixed-file index for `file`, lazily registering it on first use and
    /// memoizing the result (including failure, so we never retry per-IO).
    /// `Ok(idx)` means disk ops may address `file` via `BackendFd::Fixed`; an
    /// error means fall back to the raw fd.
    ///
    /// The index is valid while `file` lives. After it is dropped, the
    /// reactor releases the slot, and another file may get the index.
    ///
    /// # Errors
    ///
    /// As [`register_fixed_buffer`](crate::register_fixed_buffer), for the
    /// fixed-file table; `RLIMIT_MEMLOCK` does not apply. Later calls for the same
    /// `file` return the first call's error, except that a file that found
    /// the table full gets another try once a slot is released.
    pub fn fixed_file_index(&self, file: &BackendFile) -> Result<u16, RegisterError> {
        if let Some((_, r)) = self
            .file_index_cache
            .borrow()
            .iter()
            .find(|(id, _)| id.is(file))
        {
            return *r;
        }
        // The table may be full of files closed since the last park.
        self.release_closed_files();
        let r = self.register_file(file.as_raw_fd());
        self.file_index_cache.borrow_mut().push((file.id(), r));
        r
    }

    /// Release the fixed-file slots of files dropped since the last call.
    /// One atomic load when there are none.
    fn release_closed_files(&self) {
        let closed = closed_files();
        if closed == self.closed_files_seen.get() {
            return;
        }
        // An op whose future was dropped, and then its file, may not have
        // looked its slot up yet: its SQE may still be queued, or on older
        // kernels a worker does the lookup (fsync, fallocate). It would run
        // on the slot's next file, so wait for it to complete. Socket ops
        // hold an `fd` and timers a timespec; a busy thread abandons timers
        // all the time, and they must not hold up the release. (One that came
        // through `ops::submit` holds nothing, and does until it completes.)
        let abandoned_disk_op = |op: &OpEntry| {
            op.orphaned && op.fd.is_none() && matches!(op.resources, Resources::None)
        };
        if self.slab_ref().iter().any(|(_, op)| abandoned_disk_op(op)) {
            return; // still behind `closed`: retried at the next call
        }
        let mut cache = self.file_index_cache.borrow_mut();
        let mut released = false;
        for (id, r) in cache.extract_if(.., |(id, _)| id.is_closed()) {
            if let Ok(idx) = r {
                self.unregister_file(idx);
                released = true;
            }
            drop(id); // after the slot, see `FileId`
        }
        if released {
            // Files that found the table full get another try.
            cache.retain(|(_, r)| *r != Err(RegisterError::TableFull));
        }
        self.closed_files_seen.set(closed);
    }

    /// Clear a slot taken by [`register_file`](Self::register_file) and
    /// return its index to the free list. No unfinished op may name it.
    fn unregister_file(&self, idx: u16) {
        // On failure the kernel holds the old file open until the slot's
        // next registration replaces it.
        let _ = self
            .ring
            .borrow_mut()
            .submitter()
            .register_files_update(u32::from(idx), &[-1]);
        self.files.release(idx);
    }

    /// Register a provided-buffer ring (`bgid`) for incremental multishot
    /// recv. `ring_addr`/`entries` describe a page-aligned `io_uring_buf`
    /// array that must stay alive until `unregister_buf_ring`.
    ///
    /// # Safety
    /// Caller upholds the ring-memory lifetime contract.
    pub(crate) unsafe fn register_buf_ring(
        &self,
        ring_addr: u64,
        entries: u16,
        bgid: u16,
    ) -> io::Result<()> {
        // IOU_PBUF_RING_INC (== 2): the kernel keeps filling ONE buffer across
        // successive recvs (advancing its internal offset), only advancing
        // `head` once the buffer is full. Essential here: with only 2 buffers
        // and zero-copy write borrows pinning them, per-recv whole-buffer
        // consumption would exhaust the ring and deadlock the recv loop.
        // io-uring 0.7.12 re-exports IOU_PBUF_RING_INC as a c_uint, but
        // register_buf_ring_with_flags takes a u16 — pass the value directly.
        const INC_FLAG: u16 = 2;
        const _: () = assert!(io_uring::types::IOU_PBUF_RING_INC == INC_FLAG as u32);
        // SAFETY: caller upholds the ring-memory lifetime contract.
        unsafe {
            self.ring
                .borrow()
                .submitter()
                .register_buf_ring_with_flags(ring_addr, entries, bgid, INC_FLAG)
        }
    }

    /// Unregister the provided-buffer ring `bgid` registered by
    /// [`register_buf_ring`](Self::register_buf_ring).
    pub(crate) fn unregister_buf_ring(&self, bgid: u16) -> io::Result<()> {
        self.ring.borrow().submitter().unregister_buf_ring(bgid)
    }
}

impl Drop for Reactor {
    /// Closing the ring fd does not synchronously wait for in-flight ops
    /// (`io_ring_exit_work` is asynchronous), so reap until the slab is
    /// empty — all futures are gone by now, hence every entry is orphaned
    /// and already has a cancel queued or a completion coming.
    fn drop(&mut self) {
        for _ in 0..500 {
            if self.slab.borrow().is_empty() {
                return;
            }
            let timeout = types::Timespec::new().nsec(10_000_000);
            let args = types::SubmitArgs::new().timespec(&timeout);
            let _ = self
                .ring
                .borrow_mut()
                .submitter()
                .submit_with_args(1, &args);
            self.reap();
        }
        // Leak rather than free memory the kernel may still write to.
        if !self.slab.borrow().is_empty() {
            let entries = std::mem::take(&mut *self.slab.borrow_mut());
            std::mem::forget(entries);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{QueueRuntime, RingConfig};

    /// A stray `unregister_buffer` (out of range, or an index that is already
    /// free) must not reach the free list: in release builds it is ignored, in
    /// debug builds it trips the assertion.
    #[test]
    fn stray_unregister_is_rejected() {
        let rt = QueueRuntime::new(RingConfig::default()).unwrap();
        let reactor = rt.reactor();
        let before = reactor.fixed_buffers_free();
        for idx in [u16::MAX, 0] {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                reactor.unregister_buffer(idx);
            }));
            assert_eq!(r.is_err(), cfg!(debug_assertions), "idx {idx}");
        }
        assert_eq!(reactor.fixed_buffers_free(), before);
    }
}
