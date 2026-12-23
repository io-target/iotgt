//! The per-thread reactor: ring ownership, op slab, park/reap loop.

use std::cell::{Cell, Ref, RefCell, RefMut};
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::rc::Rc;

use io_uring::{IoUring, Probe, opcode, squeue, types};

/// Fixed-buffer table slots, per queue thread. A connection needs one for
/// its data-buffer pool, or it is refused, and two more for a provided-buffer
/// recv ring. Sized so that the harness's connection limit (256) is reached
/// first even with every connection on one thread. An empty slot costs one
/// kernel pointer.
const MAX_REG_BUFS: u16 = 1024;
/// Fixed-file table slots: the cap on open backend files registered on one
/// queue thread at once. A handful in practice (one per backing store); sized
/// well above that. Past it, further files fall back to plain (non-registered)
/// IO. Registered sparsely on the same ring as the buffer table (separate
/// tables).
const MAX_REG_FILES: u16 = 64;
use slab::Slab;

use crate::uring::cqe::CqeResult;
use crate::uring::file::{BackendFile, FileId, closed_files};
use crate::uring::op::{IGNORE_USER_DATA, OpEntry, Resources};
use crate::uring::ops::SharedFd;
use crate::uring::register_error::RegisterError;

thread_local! {
    static CURRENT: RefCell<Option<Rc<Reactor>>> = const { RefCell::new(None) };
}

/// Backstop wait inside the park loop: bounds the damage of any missed
/// wakeup to 1 s without ever being the *intended* wake mechanism (CQEs
/// wake it long before this). Kept coarse so an idle thread re-parks at
/// 1 Hz rather than 10 Hz.
const PARK_SAFETY_SECS: u64 = 1;

/// `IORING_ENTER_GETEVENTS` for the raw spin-mode enter (the io-uring crate
/// only sets it when `want > 0`, but DEFER_TASKRUN needs it to post CQEs).
const ENTER_GETEVENTS: u32 = 1;

/// Classifies a submitted SQE for the per-type counters. Most ops are
/// `Other`; network send/recv and backend storage read/write are split
/// out so the stats expose the op mix.
#[derive(Clone, Copy)]
pub(in crate::uring) enum SqeClass {
    Other,
    Send,
    Recv,
    Read,
    Write,
}

/// Lifetime ring counters for one queue thread. A snapshot of the
/// owning thread's `Cell` counters; obtainable only on that thread
/// (via [`Reactor::stats`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReactorStats {
    /// Park-hook waits (`submit_and_wait` from `on_thread_park`) — the
    /// thread's idle `io_uring_enter` count, and the syscall-batching
    /// denominator (`sqes / parks` ≈ ops per syscall).
    pub parks: u64,
    /// SQEs pushed to the submission ring (all op types).
    pub sqes: u64,
    /// Network send SQEs (Send/SendMsg/SendMsgZc) — a subset of `sqes`.
    pub send_sqes: u64,
    /// Network recv SQEs (Recv) — a subset of `sqes`.
    pub recv_sqes: u64,
    /// Backend storage read SQEs (file/bdev positional Read) — a subset
    /// of `sqes`. Zero for the memory/null backends (served in-CPU, no
    /// ring op).
    pub read_sqes: u64,
    /// Backend storage write SQEs (file/bdev positional Write) — a subset
    /// of `sqes`. Zero for the memory/null backends.
    pub write_sqes: u64,
    /// CQEs reaped from the completion ring.
    pub cqes: u64,
    /// Histogram of backend storage read+write SQEs carried by each ring
    /// submission (`io_uring_enter`), log2 buckets for 1 / 2 / 3-4 / 5-8 /
    /// 9-16 / 17+. Submissions carrying no backend IO (pure waits, network
    /// or poll traffic) are not recorded.
    pub rw_submit_hist: [u64; 6],
}

/// The live counters behind [`ReactorStats`]: plain `Cell`s, written
/// only by the owning thread — no atomics on the IO path.
#[derive(Default)]
struct StatCells {
    parks: Cell<u64>,
    sqes: Cell<u64>,
    send_sqes: Cell<u64>,
    recv_sqes: Cell<u64>,
    read_sqes: Cell<u64>,
    write_sqes: Cell<u64>,
    cqes: Cell<u64>,
    /// Backend read+write SQEs per submission, log2-bucketed (see
    /// [`ReactorStats::rw_submit_hist`]).
    rw_submit_hist: [Cell<u64>; 6],
    /// `read_sqes + write_sqes` at the previous submission — the delta at
    /// each submit is that submission's backend-IO batch.
    last_rw: Cell<u64>,
}

impl StatCells {
    #[inline]
    /// Record the backend read/write SQEs this ring submission carries
    /// (the delta of the typed counters since the previous submission).
    fn note_submit(&self) {
        let rw = self.read_sqes.get() + self.write_sqes.get();
        let batch = rw - self.last_rw.get();
        self.last_rw.set(rw);
        let idx = match batch {
            0 => return,
            1 => 0,
            2 => 1,
            3..=4 => 2,
            5..=8 => 3,
            9..=16 => 4,
            _ => 5,
        };
        Self::bump(&self.rw_submit_hist[idx as usize]);
    }

    fn bump(cell: &Cell<u64>) {
        cell.set(cell.get() + 1);
    }
}

/// Ring geometry for one queue thread.
#[derive(Debug, Clone, Copy)]
pub struct RingConfig {
    /// SQ ring entries (power of two).
    pub sq_entries: u32,
    /// CQ ring entries; sized larger than the SQ for multishot headroom.
    pub cq_entries: u32,
}

impl Default for RingConfig {
    fn default() -> Self {
        RingConfig {
            sq_entries: 256,
            cq_entries: 1024,
        }
    }
}

/// A transport park-probe: drains a foreign completion source before the
/// thread sleeps (see [`Reactor::add_park_probe`]).
type ParkProbe = Box<dyn Fn() -> bool>;

/// Spin predicate for a park-probe: evaluated on every park pass; `true`
/// keeps the thread busy-spinning (poll mode with IO in flight), `false`
/// lets it sleep (the probe must have armed a wake source by then).
type SpinWhile = Box<dyn Fn() -> bool>;

/// Thread-local io_uring reactor.
///
/// Created via [`crate::uring::QueueRuntime`]; ops reach it through the
/// thread-local handle. All methods are single-threaded by construction
/// (`Reactor` is neither `Send` nor `Sync`).
pub struct Reactor {
    // Field order is load-bearing: the ring must drop (and the kernel must
    // finish or cancel every in-flight op, see `Drop`) before the slab
    // frees the buffers those ops reference.
    ring: RefCell<IoUring>,
    slab: RefCell<Slab<OpEntry>>,
    stats: StatCells,
    /// Transport park-probes (`add_park_probe`), run by [`Self::park`] before
    /// each sleep. A probe drains its own completion source (e.g. an RDMA CQ)
    /// and wakes tasks; returning `true` means it produced work and the park
    /// must not sleep. Returning `false` promises the probe armed its own
    /// wakeup (an event on an fd with a registered ring op) first.
    park_probes: RefCell<Vec<(u64, ParkProbe, Option<SpinWhile>)>>,
    next_probe_id: Cell<u64>,
    /// Free indices into the ring's fixed-buffer table. Empty when there is
    /// no table (`buf_table` is the reason) or every slot is claimed; either
    /// way [`Self::register_buffer`] fails. A non-empty pop therefore
    /// *implies* the fixed ops are usable.
    free_bufs: RefCell<Vec<u16>>,
    /// Whether the ring has a fixed-buffer table, else why not: the kernel
    /// lacks `READV_FIXED`/`WRITEV_FIXED` or sparse tables, or refused it.
    buf_table: Result<(), RegisterError>,
    /// Free indices into the ring's fixed-file table, like `free_bufs`; with
    /// none, disk ops stay on the plain (non-registered) fd.
    free_files: RefCell<Vec<u16>>,
    /// Whether the ring has a fixed-file table, else why not.
    file_table: Result<(), RegisterError>,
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

impl std::fmt::Debug for Reactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reactor")
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

impl Reactor {
    /// Build the ring and install this reactor as the thread's current one.
    ///
    /// Fails if the thread already has a live reactor.
    pub(in crate::uring) fn init(config: RingConfig) -> io::Result<Rc<Reactor>> {
        CURRENT.with(|current| {
            let mut current = current.borrow_mut();
            if current.is_some() {
                return Err(io::Error::other("thread already has a iotgt-uring reactor"));
            }
            let ring = IoUring::builder()
                .setup_single_issuer()
                .setup_defer_taskrun()
                .setup_cqsize(config.cq_entries)
                .build(config.sq_entries)?;
            // Enable fixed-buffer (`READV_FIXED`/`WRITEV_FIXED`) registration
            // when the kernel supports those ops AND a sparse buffer table.
            // The whole table is reserved once here; each connection pool
            // claims one slot for its arena. On any gap, leave the table
            // empty; the kept error is why every registration then fails.
            let mut probe = Probe::new();
            let buf_table = ring
                .submitter()
                .register_probe(&mut probe)
                .and_then(|()| {
                    if probe.is_supported(opcode::ReadvFixed::CODE)
                        && probe.is_supported(opcode::WritevFixed::CODE)
                    {
                        ring.submitter()
                            .register_buffers_sparse(u32::from(MAX_REG_BUFS))
                    } else {
                        Err(io::Error::from_raw_os_error(libc::EINVAL))
                    }
                })
                .map_err(|e| RegisterError::no_table(&e));
            // Pop from the back so indices hand out 0, 1, 2, …
            let free_bufs = if buf_table.is_ok() {
                (0..MAX_REG_BUFS).rev().collect()
            } else {
                Vec::new()
            };
            // Reserve a sparse fixed-file table too (separate from the buffer
            // table). Backend fds register lazily into it; on any gap, leave it
            // empty so disk ops stay on plain (non-registered) fds.
            let file_table = ring
                .submitter()
                .register_files_sparse(u32::from(MAX_REG_FILES))
                .map_err(|e| RegisterError::no_table(&e));
            let free_files = if file_table.is_ok() {
                (0..MAX_REG_FILES).rev().collect()
            } else {
                Vec::new()
            };
            let reactor = Rc::new(Reactor {
                ring: RefCell::new(ring),
                slab: RefCell::new(Slab::with_capacity(config.cq_entries as usize)),
                stats: StatCells::default(),
                park_probes: RefCell::new(Vec::new()),
                next_probe_id: Cell::new(0),
                free_bufs: RefCell::new(free_bufs),
                buf_table,
                free_files: RefCell::new(free_files),
                file_table,
                file_index_cache: RefCell::new(Vec::new()),
                closed_files_seen: Cell::new(closed_files()),
            });
            *current = Some(Rc::clone(&reactor));
            Ok(reactor)
        })
    }

    pub(in crate::uring) fn clear_current() {
        CURRENT.with(|current| current.borrow_mut().take());
    }

    /// The current thread's reactor, if a [`crate::uring::QueueRuntime`] is live.
    pub(in crate::uring) fn current() -> io::Result<Rc<Reactor>> {
        CURRENT
            .with(|current| current.borrow().clone())
            .ok_or_else(|| io::Error::other("no iotgt-uring reactor on this thread"))
    }

    /// Whether the current thread has a live reactor. Safe to call while the
    /// thread's locals are being destroyed.
    pub(in crate::uring) fn on_this_thread() -> bool {
        CURRENT
            .try_with(|current| current.try_borrow().is_ok_and(|c| c.is_some()))
            .unwrap_or(false)
    }

    /// `on_thread_park` hook: park the thread inside `io_uring_enter`.
    pub(in crate::uring) fn park_current() {
        let reactor = CURRENT.with(|current| current.borrow().clone());
        if let Some(reactor) = reactor {
            reactor.park();
        }
    }

    pub(in crate::uring) fn slab_mut(&self) -> RefMut<'_, Slab<OpEntry>> {
        self.slab.borrow_mut()
    }

    fn slab_ref(&self) -> Ref<'_, Slab<OpEntry>> {
        self.slab.borrow()
    }

    /// Register a transport park-probe (see the field doc on `park_probes`);
    /// returns an id for [`Self::remove_park_probe`]. The probe MUST be
    /// removed before the resources it polls are torn down.
    /// `spin`: an optional predicate evaluated on every park pass — while it
    /// returns `true`, `Self::park` busy-spins (reap + probes in a loop)
    /// instead of sleeping: the poll-mode trade of one core for latency,
    /// scoped to when the transport actually has work in flight. When it
    /// returns `false` the probe must have armed a wake source before
    /// letting the pass reach the sleep. The park hook is the *real* parker
    /// here: it must not return without a woken waker, because returning
    /// puts the thread on tokio's condvar, which ring CQEs cannot wake.
    pub fn add_park_probe(&self, probe: ParkProbe, spin: Option<SpinWhile>) -> u64 {
        let id = self.next_probe_id.get();
        self.next_probe_id.set(id + 1);
        self.park_probes.borrow_mut().push((id, probe, spin));
        id
    }

    /// Remove a probe registered by [`Self::add_park_probe`].
    pub fn remove_park_probe(&self, id: u64) {
        self.park_probes
            .borrow_mut()
            .retain(|(pid, _, _)| *pid != id);
    }

    /// Run every park-probe; `true` if any produced work (woke a waker).
    /// All probes run even after one reports work, so every connection's
    /// completion source is drained per park cycle.
    fn run_park_probes(&self) -> bool {
        let probes = self.park_probes.borrow();
        let mut work = false;
        for (_, probe, _) in probes.iter() {
            work |= probe();
        }
        work
    }

    /// Whether any registered probe's spin predicate demands spin right now.
    fn spin_requested(&self) -> bool {
        self.park_probes
            .borrow()
            .iter()
            .any(|(_, _, spin)| spin.as_ref().is_some_and(|f| f()))
    }

    /// In-flight op count in the slab (kernel-visible ops).
    pub fn pending_ops(&self) -> usize {
        self.slab_ref().len()
    }

    /// Snapshot the lifetime ring counters (owning thread only).
    pub fn stats(&self) -> ReactorStats {
        ReactorStats {
            parks: self.stats.parks.get(),
            sqes: self.stats.sqes.get(),
            send_sqes: self.stats.send_sqes.get(),
            recv_sqes: self.stats.recv_sqes.get(),
            read_sqes: self.stats.read_sqes.get(),
            write_sqes: self.stats.write_sqes.get(),
            cqes: self.stats.cqes.get(),
            rw_submit_hist: std::array::from_fn(|i| self.stats.rw_submit_hist[i].get()),
        }
    }

    /// Zero the ring counters (owning thread only) — the stats-clear
    /// path; in-flight ops keep counting from zero.
    pub fn reset_stats(&self) {
        self.stats.parks.set(0);
        self.stats.sqes.set(0);
        self.stats.send_sqes.set(0);
        self.stats.recv_sqes.set(0);
        self.stats.read_sqes.set(0);
        self.stats.write_sqes.set(0);
        self.stats.cqes.set(0);
        for cell in &self.stats.rw_submit_hist {
            cell.set(0);
        }
        self.stats.last_rw.set(0);
    }

    /// Count a successfully pushed SQE: the total plus, for network
    /// send/recv and backend read/write, the per-type counter.
    #[inline]
    fn count_sqe(&self, class: SqeClass) {
        StatCells::bump(&self.stats.sqes);
        match class {
            SqeClass::Send => StatCells::bump(&self.stats.send_sqes),
            SqeClass::Recv => StatCells::bump(&self.stats.recv_sqes),
            SqeClass::Read => StatCells::bump(&self.stats.read_sqes),
            SqeClass::Write => StatCells::bump(&self.stats.write_sqes),
            SqeClass::Other => {}
        }
    }

    /// Reserve a slab entry, build the SQE with its key as `user_data`,
    /// and push it to the SQ ring (flushing with a submit syscall only if
    /// the ring is full). The entry keeps `resources` and `fd` until the
    /// terminal CQE.
    pub(in crate::uring) fn submit_op(
        &self,
        build: impl FnOnce(u64) -> squeue::Entry,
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
        let sqe = build(key as u64);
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
    pub(in crate::uring) fn orphan(&self, key: usize) {
        {
            let mut slab = self.slab.borrow_mut();
            let Some(entry) = slab.get_mut(key) else {
                return;
            };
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
    pub(in crate::uring) fn park(&self) {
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
            let result = CqeResult {
                result: cqe.result(),
                flags: cqe.flags(),
            };
            if !result.more() {
                entry.terminated = true;
            }
            if entry.orphaned {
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
    pub unsafe fn register_buffer(&self, ptr: *const u8, len: usize) -> Result<u16, RegisterError> {
        self.buf_table?;
        let idx = self
            .free_bufs
            .borrow_mut()
            .pop()
            .ok_or(RegisterError::TableFull)?;
        let iov = libc::iovec {
            iov_base: ptr.cast_mut().cast(),
            iov_len: len,
        };
        // SAFETY: the caller guarantees `ptr..ptr+len` stays valid and
        // unmoved until the slot is cleared in `unregister_buffer`, after
        // the reactor has drained in-flight ops that may reference it.
        let r = unsafe {
            self.ring
                .borrow_mut()
                .submitter()
                .register_buffers_update(u32::from(idx), &[iov], None)
        };
        if let Err(e) = r {
            self.free_bufs.borrow_mut().push(idx);
            return Err(RegisterError::refused(&e));
        }
        Ok(idx)
    }

    /// Why this ring has no fixed-buffer table, if it has none. It never gets
    /// one later, so every [`register_buffer`](Self::register_buffer) then
    /// fails with this error.
    pub fn fixed_buffer_table(&self) -> Result<(), RegisterError> {
        self.buf_table
    }

    /// Whether this ring has a fixed-buffer table at all. When false, every
    /// [`register_buffer`](Self::register_buffer) fails, with the reason.
    /// True does not mean the next one succeeds.
    pub fn fixed_buffers_supported(&self) -> bool {
        self.buf_table.is_ok()
    }

    /// Number of unclaimed slots in the fixed-buffer table.
    pub fn fixed_buffers_free(&self) -> usize {
        self.free_bufs.borrow().len()
    }

    /// Release a fixed-buffer slot taken by [`register_buffer`](Self::register_buffer),
    /// clearing the kernel's pin and returning the index to the free list.
    /// Pass each index exactly once. An index that is out of range or
    /// already free is ignored (and trips a debug assertion), so a stray
    /// call cannot corrupt the free list.
    pub fn unregister_buffer(&self, idx: u16) {
        let stray = self.buf_table.is_err()
            || idx >= MAX_REG_BUFS
            || self.free_bufs.borrow().contains(&idx);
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
        self.free_bufs.borrow_mut().push(idx);
    }

    /// Claim a fixed-file slot for `fd` and return its table index. Mirrors
    /// [`register_buffer`](Self::register_buffer), errors included.
    fn register_file(&self, fd: RawFd) -> Result<u16, RegisterError> {
        self.file_table?;
        let idx = self
            .free_files
            .borrow_mut()
            .pop()
            .ok_or(RegisterError::TableFull)?;
        let r = self
            .ring
            .borrow_mut()
            .submitter()
            .register_files_update(u32::from(idx), &[fd]);
        if let Err(e) = r {
            self.free_files.borrow_mut().push(idx);
            return Err(RegisterError::refused(&e));
        }
        Ok(idx)
    }

    /// Fixed-file index for `file`, lazily registering it on first use and
    /// memoizing the result (including failure, so we never retry per-IO).
    /// `Ok(idx)` means disk ops may address `file` via `types::Fixed`; an
    /// error means fall back to the raw fd.
    ///
    /// The index is valid while `file` lives. After it is dropped, the
    /// reactor releases the slot, and another file may get the index.
    ///
    /// # Errors
    ///
    /// As [`register_buffer`](Self::register_buffer), for the fixed-file
    /// table; `RLIMIT_MEMLOCK` does not apply. Later calls for the same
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
        // all the time, and they must not hold up the release.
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
        self.free_files.borrow_mut().push(idx);
    }

    /// Whether this ring has a fixed-file table at all. When false, every
    /// [`fixed_file_index`](Self::fixed_file_index) fails, with the reason.
    pub fn fixed_files_supported(&self) -> bool {
        self.file_table.is_ok()
    }

    /// Register a provided-buffer ring (`bgid`) for incremental multishot
    /// recv. `ring_addr`/`entries` describe a page-aligned `io_uring_buf`
    /// array that must stay alive until `unregister_buf_ring`.
    ///
    /// # Safety
    /// Caller upholds the ring-memory lifetime contract.
    pub(in crate::uring) unsafe fn register_buf_ring(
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
    pub(in crate::uring) fn unregister_buf_ring(&self, bgid: u16) -> io::Result<()> {
        self.ring.borrow().submitter().unregister_buf_ring(bgid)
    }

    /// Wait until every in-flight op has reached its terminal CQE.
    ///
    /// Use before tearing down memory referenced by raw ops (queue
    /// teardown). Sleeps are themselves ops, so the check excludes the op
    /// issued by the current iteration by sampling before sleeping.
    pub async fn drain(&self) {
        loop {
            if self.pending_ops() == 0 {
                return;
            }
            if let Ok(sleep) = crate::uring::ops::sleep(std::time::Duration::from_micros(500)) {
                let _ = sleep.await;
            } else {
                return;
            }
        }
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
