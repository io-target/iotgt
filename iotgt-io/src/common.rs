//! What a reactor needs whichever driver does its I/O: the counters, the
//! limits, the slot tables, the park-probes and the thread's current reactor.
//!
//! `Reactor` itself is the driver's (`reactor.rs`). The methods here are the
//! ones that only use fields every driver has.

use std::cell::{Cell, Ref, RefCell, RefMut};
use std::io;
use std::rc::{Rc, Weak};

use slab::Slab;

use crate::op::OpEntry;
use crate::reactor::Reactor;
use crate::register_error::RegisterError;

/// Fixed-buffer table slots, per queue thread. A connection needs one for
/// its data-buffer pool, or it is refused, and two more for a provided-buffer
/// recv ring. Sized so that the harness's connection limit (256) is reached
/// first even with every connection on one thread. An empty slot costs one
/// kernel pointer.
pub(crate) const MAX_REG_BUFS: u16 = 1024;
/// Fixed-file table slots: the cap on open backend files registered on one
/// queue thread at once. A handful in practice (one per backing store); sized
/// well above that. Past it, further files fall back to plain (non-registered)
/// IO. Registered sparsely on the same ring as the buffer table (separate
/// tables).
pub(crate) const MAX_REG_FILES: u16 = 64;

/// Backstop wait inside the park loop: bounds the damage of any missed
/// wakeup to 1 s without ever being the *intended* wake mechanism (CQEs
/// wake it long before this). Kept coarse so an idle thread re-parks at
/// 1 Hz rather than 10 Hz.
pub(crate) const PARK_SAFETY_SECS: u64 = 1;

thread_local! {
    static CURRENT: RefCell<Option<Rc<Reactor>>> = const { RefCell::new(None) };
}

/// Classifies a submitted SQE for the per-type counters. Most ops are
/// `Other`; network send/recv and backend storage read/write are split
/// out so the stats expose the op mix.
#[derive(Debug, Clone, Copy)]
pub enum SqeClass {
    /// None of the others.
    Other,
    /// Network send.
    Send,
    /// Network recv.
    Recv,
    /// Storage read.
    Read,
    /// Storage write.
    Write,
}

/// Lifetime ring counters for one queue thread. A snapshot of the
/// owning thread's `Cell` counters; obtainable only on that thread
/// (via [`Reactor::stats`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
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
pub(crate) struct StatCells {
    pub(crate) parks: Cell<u64>,
    sqes: Cell<u64>,
    send_sqes: Cell<u64>,
    recv_sqes: Cell<u64>,
    read_sqes: Cell<u64>,
    write_sqes: Cell<u64>,
    pub(crate) cqes: Cell<u64>,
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
    pub(crate) fn note_submit(&self) {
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

    pub(crate) fn bump(cell: &Cell<u64>) {
        cell.set(cell.get() + 1);
    }
}

/// Ring geometry for one queue thread.
///
/// Fields may be added, so start from the default:
///
/// ```
/// let mut c = iotgt_io::RingConfig::default();
/// c.sq_entries = 512;
/// ```
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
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
pub(crate) type ProbeFn = Box<dyn Fn() -> bool>;

/// Spin predicate for a park-probe: evaluated on every park pass; `true`
/// keeps the thread busy-spinning (poll mode with IO in flight), `false`
/// lets it sleep (the probe must have armed a wake source by then).
pub(crate) type SpinWhile = Box<dyn Fn() -> bool>;

/// A park-probe that [`add_park_probe`](crate::add_park_probe) registered;
/// dropping this removes it.
///
/// It stays on its thread (it is not `Send`), but does not keep the reactor
/// alive: the probes end with the reactor, and dropping this later does nothing.
///
/// # Panics
///
/// It must not be dropped inside a probe or a `spin` predicate: that panics.
#[derive(Debug)]
#[must_use = "dropping it removes the probe"]
pub struct ParkProbe {
    pub(crate) reactor: Weak<Reactor>,
    pub(crate) id: u64,
}

impl Drop for ParkProbe {
    fn drop(&mut self) {
        if let Some(reactor) = self.reactor.upgrade() {
            reactor.remove_park_probe(self.id);
        }
    }
}

/// The slots of one of the ring's sparse fixed tables.
pub(crate) struct SlotTable {
    /// Whether the ring has the table, else why not.
    table: Result<(), RegisterError>,
    /// Free indices; empty without a table.
    free: RefCell<Vec<u16>>,
}

impl SlotTable {
    /// `setup` is the kernel's answer to reserving a table of `slots`.
    pub(crate) fn new(setup: io::Result<()>, slots: u16) -> SlotTable {
        let table = setup.map_err(|e| RegisterError::no_table(&e));
        let slots = if table.is_ok() { slots } else { 0 };
        SlotTable {
            table,
            // Popped from the back, so indices hand out 0, 1, 2, …
            free: RefCell::new((0..slots).rev().collect()),
        }
    }

    /// Take a free slot and fill it with `register`; if the kernel refuses,
    /// the slot stays free.
    pub(crate) fn claim(
        &self,
        register: impl FnOnce(u16) -> io::Result<()>,
    ) -> Result<u16, RegisterError> {
        self.table?;
        let idx = self
            .free
            .borrow_mut()
            .pop()
            .ok_or(RegisterError::TableFull)?;
        if let Err(e) = register(idx) {
            self.release(idx);
            return Err(RegisterError::refused(&e));
        }
        Ok(idx)
    }

    /// Whether `idx` is a slot that [`claim`](Self::claim) gave out, of the
    /// `slots` in the table.
    pub(crate) fn holds(&self, idx: u16, slots: u16) -> bool {
        self.table.is_ok() && idx < slots && !self.free.borrow().contains(&idx)
    }

    /// Return a cleared slot to the free list.
    pub(crate) fn release(&self, idx: u16) {
        self.free.borrow_mut().push(idx);
    }
}

/// io_uring capabilities of the running kernel that iotgt cares about.
#[derive(Debug, Clone, Copy)]
#[allow(missing_docs)]
#[non_exhaustive]
pub struct Features {
    /// `SINGLE_ISSUER | DEFER_TASKRUN` ring creation works (6.1+).
    pub defer_taskrun: bool,
    pub recv: bool,
    pub send: bool,
    pub sendmsg: bool,
    pub send_zc: bool,
    pub sendmsg_zc: bool,
    pub accept: bool,
    pub accept_multi: bool,
    pub read: bool,
    pub write: bool,
    pub readv: bool,
    pub writev: bool,
    /// Vectored fixed-buffer reads (6.15+); every queue needs them.
    pub readv_fixed: bool,
    /// Vectored fixed-buffer writes (6.15+); every queue needs them.
    pub writev_fixed: bool,
    pub fsync: bool,
    pub fallocate: bool,
    pub timeout: bool,
    pub async_cancel: bool,
    /// Provided-buffer-ring registration is available (phase-2 multishot
    /// recv).
    pub buf_ring: bool,
    /// Multishot `RECV` opcode is available (provided-buffer-ring recv).
    pub recv_multi: bool,
}

impl Features {
    /// Everything that the data path of a queue thread needs.
    pub fn data_path_ok(&self) -> bool {
        self.defer_taskrun
            && self.recv
            && self.send
            && self.sendmsg
            && self.accept_multi
            && self.read
            && self.write
            && self.readv
            && self.writev
            && self.readv_fixed
            && self.writev_fixed
            && self.fsync
            && self.fallocate
            && self.timeout
            && self.async_cancel
    }
}

impl std::fmt::Debug for Reactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reactor")
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

impl Reactor {
    /// Install the reactor that `build` makes as the thread's current one.
    ///
    /// Fails if the thread already has a live reactor.
    pub(crate) fn install(build: impl FnOnce() -> io::Result<Reactor>) -> io::Result<Rc<Reactor>> {
        CURRENT.with(|current| {
            let mut current = current.borrow_mut();
            if current.is_some() {
                return Err(io::Error::other("thread already has an iotgt-io reactor"));
            }
            let reactor = Rc::new(build()?);
            *current = Some(Rc::clone(&reactor));
            Ok(reactor)
        })
    }

    pub(crate) fn clear_current() {
        CURRENT.with(|current| current.borrow_mut().take());
    }

    /// The current thread's reactor, if a [`crate::QueueRuntime`] is live.
    pub(crate) fn current() -> io::Result<Rc<Reactor>> {
        CURRENT
            .with(|current| current.borrow().clone())
            .ok_or_else(|| io::Error::other("no iotgt-io reactor on this thread"))
    }

    /// Whether the current thread has a live reactor. Safe to call while the
    /// thread's locals are being destroyed.
    pub(crate) fn on_this_thread() -> bool {
        CURRENT
            .try_with(|current| current.try_borrow().is_ok_and(|c| c.is_some()))
            .unwrap_or(false)
    }

    /// `on_thread_park` hook: park the thread inside `io_uring_enter`.
    pub(crate) fn park_current() {
        let reactor = CURRENT.with(|current| current.borrow().clone());
        if let Some(reactor) = reactor {
            reactor.park();
        }
    }

    pub(crate) fn slab_mut(&self) -> RefMut<'_, Slab<OpEntry>> {
        self.slab.borrow_mut()
    }

    pub(crate) fn slab_ref(&self) -> Ref<'_, Slab<OpEntry>> {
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
    pub(crate) fn add_park_probe(&self, probe: ProbeFn, spin: Option<SpinWhile>) -> u64 {
        let id = self.next_probe_id.get();
        self.next_probe_id.set(id + 1);
        self.park_probes.borrow_mut().push((id, probe, spin));
        id
    }

    /// Remove a probe registered by [`Self::add_park_probe`].
    pub(crate) fn remove_park_probe(&self, id: u64) {
        let mut probes = self.park_probes.borrow_mut();
        let found = probes.iter().position(|(pid, _, _)| *pid == id);
        let removed = found.map(|i| probes.remove(i));
        drop(probes); // first: `removed` may own another `ParkProbe`
        drop(removed);
    }

    /// Run every park-probe; `true` if any produced work (woke a waker).
    /// All probes run even after one reports work, so every connection's
    /// completion source is drained per park cycle.
    pub(crate) fn run_park_probes(&self) -> bool {
        let probes = self.park_probes.borrow();
        let mut work = false;
        for (_, probe, _) in probes.iter() {
            work |= probe();
        }
        work
    }

    /// Whether any registered probe's spin predicate demands spin right now.
    pub(crate) fn spin_requested(&self) -> bool {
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
    pub(crate) fn reset_stats(&self) {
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
    pub(crate) fn count_sqe(&self, class: SqeClass) {
        StatCells::bump(&self.stats.sqes);
        match class {
            SqeClass::Send => StatCells::bump(&self.stats.send_sqes),
            SqeClass::Recv => StatCells::bump(&self.stats.recv_sqes),
            SqeClass::Read => StatCells::bump(&self.stats.read_sqes),
            SqeClass::Write => StatCells::bump(&self.stats.write_sqes),
            SqeClass::Other => {}
        }
    }

    /// Why this ring has no fixed-buffer table, if it has none. It never gets
    /// one later, so every [`register_fixed_buffer`](crate::register_fixed_buffer)
    /// then fails with this error. `Ok` does not mean the next one succeeds.
    pub fn fixed_buffer_table(&self) -> Result<(), RegisterError> {
        self.bufs.table
    }

    /// Number of unclaimed slots in the fixed-buffer table.
    pub fn fixed_buffers_free(&self) -> usize {
        self.bufs.free.borrow().len()
    }

    /// Why this ring has no fixed-file table, if it has none. Every
    /// [`fixed_file_index`](Self::fixed_file_index) then fails with this error.
    pub fn fixed_file_table(&self) -> Result<(), RegisterError> {
        self.files.table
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
            if let Ok(sleep) = crate::ops::sleep(std::time::Duration::from_micros(500)) {
                let _ = sleep.await;
            } else {
                return;
            }
        }
    }
}
