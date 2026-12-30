//! The per-thread reactor of the compio driver: a `Proactor`, polled where the
//! io_uring one enters the kernel. The op slab, and what an entry owns, is the
//! same.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io;
use std::mem::ManuallyDrop;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::task::Poll;
use std::time::{Duration, Instant};

use compio_driver::{Cancel, Decision, Extra, OpCode, OpType, Proactor, PushEntry};
use slab::Slab;

use crate::common::{
    MAX_REG_BUFS, MAX_REG_FILES, PARK_SAFETY_SECS, ProbeFn, RingConfig, SlotTable, SpinWhile,
    SqeClass, StatCells,
};
use crate::compio::lower::ToCompio;
use crate::cqe::Completion;
use crate::file::BackendFile;
use crate::op::{OpEntry, Resources};
use crate::ops::SharedFd;
use crate::register_error::RegisterError;

/// Completions that no slab entry has yet, by slab key: compio reports them in
/// the middle of a call into the proactor.
type Done = Rc<RefCell<VecDeque<(usize, Completion)>>>;

/// The slab entry of an op that is being built.
pub(crate) struct Entry<'a> {
    /// What the entry will keep open until compio has dropped the op.
    pub(super) fd: &'a mut Option<SharedFd>,
    key: usize,
    done: &'a Done,
}

impl Entry<'_> {
    /// Where a multishot op reports a completion that is not its last.
    pub(super) fn more(&self) -> More {
        More {
            key: self.key,
            done: Rc::clone(self.done),
        }
    }
}

/// See [`Entry::more`].
pub(super) struct More {
    key: usize,
    done: Done,
}

impl More {
    pub(super) fn push(&self, n: usize) {
        let step = Completion::new(&Ok(n), true);
        self.done.borrow_mut().push_back((self.key, step));
    }
}

/// An op as compio holds it. Its drop is the op's last completion: compio
/// drops an op only once neither the poller nor a pool thread uses it, so from
/// then on the entry may be freed.
struct Flight<O> {
    op: O,
    result: io::Result<usize>,
    key: usize,
    done: Done,
}

// SAFETY: each method is `op`'s.
unsafe impl<O: OpCode> OpCode for Flight<O> {
    type Control = O::Control;

    unsafe fn init(&mut self, control: &mut O::Control) {
        // SAFETY: the caller's contract is the same.
        unsafe { self.op.init(control) }
    }

    fn pre_submit(&mut self, control: &mut O::Control) -> io::Result<Decision> {
        self.op.pre_submit(control)
    }

    fn op_type(&mut self, control: &mut O::Control) -> Option<OpType> {
        self.op.op_type(control)
    }

    fn operate(&mut self, control: &mut O::Control) -> Poll<io::Result<usize>> {
        self.op.operate(control)
    }

    unsafe fn set_result(
        &mut self,
        control: &mut O::Control,
        result: &io::Result<usize>,
        extra: &Extra,
    ) {
        // SAFETY: the caller's contract is the same.
        unsafe { self.op.set_result(control, result, extra) };
        self.result = match result {
            Ok(n) => Ok(*n),
            Err(e) => Err(io::Error::from_raw_os_error(
                e.raw_os_error().unwrap_or(libc::EIO),
            )),
        };
    }
}

impl<O> Drop for Flight<O> {
    fn drop(&mut self) {
        let last = Completion::new(&self.result, false);
        self.done.borrow_mut().push_back((self.key, last));
    }
}

/// Thread-local reactor on compio.
///
/// Created via [`crate::QueueRuntime`]; ops reach it through the
/// thread-local handle. All methods are single-threaded by construction
/// (`Reactor` is neither `Send` nor `Sync`).
pub struct Reactor {
    /// Leaked with the slab if an op is still in it at the end, see `Drop`.
    proactor: ManuallyDrop<RefCell<Proactor>>,
    /// How to cancel the op of each slab key; does nothing once it completed.
    cancels: RefCell<Vec<Option<Cancel>>>,
    done: Done,
    /// When each sleep ends, with its slab key. A `timerfd` for each would need
    /// a free fd, and teardown must be able to wait without one.
    timers: RefCell<Vec<(Instant, usize)>>,
    pub(crate) slab: RefCell<Slab<OpEntry>>,
    pub(crate) stats: StatCells,
    /// Transport park-probes (`add_park_probe`), run by [`Self::park`] before
    /// each sleep. A probe drains its own completion source and wakes tasks;
    /// returning `true` means it produced work and the park must not sleep.
    /// Returning `false` promises the probe armed its own wakeup first.
    pub(crate) park_probes: RefCell<Vec<(u64, ProbeFn, Option<SpinWhile>)>>,
    pub(crate) next_probe_id: Cell<u64>,
    /// Slots are handed out as on io_uring, but nothing is pinned.
    pub(crate) bufs: SlotTable,
    /// Without a table: this driver has no registered files.
    pub(crate) files: SlotTable,
}

impl Reactor {
    /// Build the proactor and install this reactor as the thread's current one.
    ///
    /// Fails if the thread already has a live reactor.
    pub(crate) fn init(config: RingConfig) -> io::Result<Rc<Reactor>> {
        Reactor::install(|| {
            let proactor = Proactor::builder().capacity(config.cq_entries).build()?;
            let no_files = Err(io::Error::from_raw_os_error(libc::EINVAL));
            Ok(Reactor {
                proactor: ManuallyDrop::new(RefCell::new(proactor)),
                cancels: RefCell::default(),
                done: Done::default(),
                timers: RefCell::default(),
                slab: RefCell::new(Slab::with_capacity(config.cq_entries as usize)),
                stats: StatCells::default(),
                park_probes: RefCell::default(),
                next_probe_id: Cell::new(0),
                bufs: SlotTable::new(Ok(()), MAX_REG_BUFS),
                files: SlotTable::new(no_files, MAX_REG_FILES),
            })
        })
    }

    /// Reserve a slab entry and hand `request`'s op to compio, which starts it
    /// at once. The entry keeps `resources` and `fd` until compio has dropped
    /// the op. A sleep only gets an entry and a time in `timers`.
    pub(crate) fn submit_op(
        &self,
        request: &impl ToCompio,
        resources: Resources,
        mut fd: Option<SharedFd>,
        class: SqeClass,
    ) -> io::Result<usize> {
        if let Some(end) = request.deadline()? {
            let key = self.slab_mut().insert(OpEntry::new(resources, fd));
            self.count_sqe(class);
            self.timers.borrow_mut().push((end, key));
            return Ok(key);
        }
        let key = self.slab_ref().vacant_key();
        let op = request.op(&mut Entry {
            fd: &mut fd,
            key,
            done: &self.done,
        })?;
        self.slab_mut().insert(OpEntry::new(resources, fd));
        self.count_sqe(class);
        self.stats.note_submit();
        let flight = Flight {
            op,
            // What it ends with if compio drops it without a result.
            result: Err(io::Error::from_raw_os_error(libc::EAGAIN)),
            key,
            done: Rc::clone(&self.done),
        };
        let mut proactor = self.proactor.borrow_mut();
        // The pool panics if the system refuses it a new thread.
        let pushed = catch_unwind(AssertUnwindSafe(|| proactor.push(flight)));
        let cancel = match pushed {
            // compio keeps the op until it has completed; we never ask for it.
            Ok(PushEntry::Pending(op)) => Some(proactor.register_cancel(&op)),
            // Completed already, or no thread for it: dropping the op reports it.
            Ok(PushEntry::Ready(_)) | Err(_) => None,
        };
        let mut cancels = self.cancels.borrow_mut();
        if cancels.len() <= key {
            cancels.resize(key + 1, None);
        }
        cancels[key] = cancel;
        Ok(key)
    }

    /// Mark an op whose future was dropped. The entry (and its resources)
    /// stays alive until compio has dropped the op, which a cancel hastens if
    /// it waits for an fd. A call on the thread pool runs to its end. The
    /// entry of a sleep is freed at once.
    pub(crate) fn orphan(&self, key: usize) {
        {
            let mut slab = self.slab_mut();
            let Some(entry) = slab.get_mut(key) else {
                return;
            };
            while let Some(result) = entry.pop_result() {
                entry.discard(result);
            }
            let mut timers = self.timers.borrow_mut();
            let timer = timers.iter().position(|&(_, k)| k == key);
            if let Some(i) = timer {
                timers.swap_remove(i);
            }
            if entry.terminated || timer.is_some() {
                slab.remove(key);
                return;
            }
            entry.orphaned = true;
            entry.waker = None;
        }
        let cancel = self.cancels.borrow_mut()[key].take();
        if let Some(cancel) = cancel {
            self.proactor.borrow_mut().cancel_token(cancel);
        }
    }

    /// Park the thread: wait for at least one completion, looping until some
    /// waker has been woken (or no ops remain).
    ///
    /// Called from Tokio's `on_thread_park`; the rules for returning are those
    /// of the io_uring driver's `park`.
    pub(crate) fn park(&self) {
        loop {
            // Ops may have completed when they were submitted.
            if self.reap() > 0 || self.run_park_probes() {
                return;
            }
            // Poll mode never sleeps; nor may the thread if a probe submitted
            // an op that completed at once.
            let wait = if self.spin_requested() || !self.done.borrow().is_empty() {
                std::hint::spin_loop();
                Duration::ZERO
            } else if self.slab_ref().is_empty() {
                // Nothing in flight: nothing could wake this thread.
                return;
            } else {
                StatCells::bump(&self.stats.parks);
                let safety = Duration::from_secs(PARK_SAFETY_SECS);
                let timers = self.timers.borrow();
                let next = timers.iter().map(|&(end, _)| end).min();
                next.map_or(safety, |end| {
                    safety.min(end.saturating_duration_since(Instant::now()))
                })
            };
            match self.poll(wait) {
                Ok(()) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
                    ) => {}
                // As on io_uring: returning would leave the thread asleep for
                // good, with nothing to say why.
                Err(e) => panic!("compio's poll failed on a live reactor: {e}"),
            }
        }
    }

    /// Collect completions, those of the sleeps that have ended among them.
    /// Sleeps come second, so that they never keep compio from being polled.
    fn poll(&self, wait: Duration) -> io::Result<()> {
        let res = self.proactor.borrow_mut().poll(Some(wait));
        let mut timers = self.timers.borrow_mut();
        if !timers.is_empty() {
            let now = Instant::now();
            // `ETIME`, as on io_uring.
            let ended = Completion::new(&Err(io::Error::from_raw_os_error(libc::ETIME)), false);
            for (_, key) in timers.extract_if(.., |&mut (end, _)| end <= now) {
                self.done.borrow_mut().push_back((key, ended));
            }
        }
        res
    }

    /// Route each new completion to its slab entry. Returns the number of
    /// wakers woken.
    fn reap(&self) -> usize {
        let mut slab = self.slab_mut();
        let mut done = self.done.borrow_mut();
        let mut woken = 0;
        while let Some((key, result)) = done.pop_front() {
            StatCells::bump(&self.stats.cqes);
            let Some(entry) = slab.get_mut(key) else {
                debug_assert!(false, "completion for unknown op {key}");
                continue;
            };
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

    /// Claim a fixed-buffer slot and return its index. Nothing is pinned: the
    /// ops that name the index do plain vectored I/O.
    ///
    /// # Errors
    ///
    /// [`RegisterError::TableFull`] with every slot claimed.
    ///
    /// # Safety
    ///
    /// As on the io_uring driver, so that callers are written once: the range
    /// must stay valid until [`unregister_buffer`](Self::unregister_buffer) has
    /// been called for the index and every op naming it has drained. This
    /// driver does not use the range itself.
    pub(crate) unsafe fn register_buffer(
        &self,
        _: *mut u8,
        _: usize,
    ) -> Result<u16, RegisterError> {
        self.bufs.claim(|_| Ok(()))
    }

    /// Release a fixed-buffer slot taken by [`register_buffer`](Self::register_buffer).
    /// Pass each index exactly once. An index that is out of range or
    /// already free is ignored (and trips a debug assertion).
    pub(crate) fn unregister_buffer(&self, idx: u16) {
        let held = self.bufs.holds(idx, MAX_REG_BUFS);
        debug_assert!(held, "unregister_buffer({idx}): not a registered index");
        if held {
            self.bufs.release(idx);
        }
    }

    /// Always [`RegisterError::Unsupported`]: disk ops use the file's fd.
    pub fn fixed_file_index(&self, _: &BackendFile) -> Result<u16, RegisterError> {
        Err(RegisterError::Unsupported)
    }

    /// Always `Unsupported`: a connection then receives without the ring.
    pub(crate) unsafe fn register_buf_ring(&self, _: u64, _: u16, _: u16) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    /// Never called with success of [`Self::register_buf_ring`] before it.
    pub(crate) fn unregister_buf_ring(&self, _: u16) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

impl Drop for Reactor {
    /// All futures are gone by now, so every op is cancelled or runs on the
    /// pool: wait until compio has dropped each.
    fn drop(&mut self) {
        for _ in 0..500 {
            self.reap();
            if self.slab_ref().is_empty() {
                // SAFETY: dropped once, here, and not used afterwards.
                unsafe { ManuallyDrop::drop(&mut self.proactor) };
                return;
            }
            let _ = self.poll(Duration::from_millis(10));
        }
        // A pool thread still runs. Leak the memory it uses, and the proactor:
        // without that, the thread itself would drop the op, and its `Rc`.
        std::mem::forget(std::mem::take(&mut *self.slab_mut()));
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
