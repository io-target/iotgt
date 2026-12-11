//! Per-queue context: the slot array plus per-queue lifetime stats.
//! Generic over the per-slot command type `C` (the SQE for NVMe, the
//! request header for NBD) so the same [`QueueCore`] serves every
//! protocol; the send list is deliberately absent — its work type belongs
//! to the transport ([`crate::engine::slotq::SendList`] instantiated next
//! to this in the transport's composite).
//!
//! The send-work type lives in the transport, not here, and so do the
//! methods that push transport work onto the list (on the transport's
//! own queue type, which holds this core next to its send list); each
//! command's response is pushed by its slot task
//! in the `queue` module.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::engine::slotq::SlotArray;

/// Optional transport-specific per-queue counters (e.g. RDMA work-request
/// classes) reported alongside [`QueueStats`] under a `"wr"` object in
/// GET_STATS. Snapshotted on the owning queue thread, like the core counters.
pub trait TransportStats: std::fmt::Debug {
    /// `(label, value)` counter pairs to emit under `"wr"`.
    fn snapshot(&self) -> Vec<(&'static str, u64)>;
    /// Zero the counters (GET_STATS `clear`).
    fn reset(&self);
}

/// Per-queue lifetime IO counters. All writers run on the owning queue
/// thread (`Cell`, hence `!Sync` — a cross-thread read cannot compile);
/// GET_STATS snapshots them *on that thread* via the mailbox. Shared as
/// `Rc` so the thread's stats list can outlive the connection without
/// pinning slot memory.
#[derive(Debug)]
pub struct QueueStats {
    /// Protocol-assigned queue id (immutable; reporting identity together
    /// with `owner`).
    pub qid: u16,
    /// Protocol-assigned owner id (e.g. the controller or session the
    /// queue belongs to); 0 until set.
    pub owner: Cell<u32>,
    /// Read commands dispatched.
    pub read_cmds: Cell<u64>,
    /// Write commands dispatched.
    pub write_cmds: Cell<u64>,
    /// Flush commands dispatched.
    pub flush_cmds: Cell<u64>,
    /// Every other command the protocol dispatches (control-path and
    /// non-read/write/flush IO commands).
    pub other_cmds: Cell<u64>,
    /// Payload bytes of successful backend reads.
    pub read_bytes: Cell<u64>,
    /// Payload bytes of successful backend writes.
    pub write_bytes: Cell<u64>,
    /// IO-path commands completed with non-success status (validation
    /// and backend failures). Control-path failures are not counted,
    /// and a pre-dispatch rejection (e.g. an unknown target or opcode)
    /// bumps this without a cmd-class counter — so the class counters
    /// do not necessarily sum to commands received.
    pub errors: Cell<u64>,
    /// Optional transport-specific counters (RDMA WR classes); `None` for
    /// transports without them (TCP). Set on the owning thread at install.
    transport: RefCell<Option<Rc<dyn TransportStats>>>,
}

/// Plain-`u64` copy of [`QueueStats`]; doubles as the fold accumulator
/// for torn-down queues ([`QueueStatsSnapshot::absorb`]).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct QueueStatsSnapshot {
    pub qid: u16,
    pub owner: u32,
    pub read_cmds: u64,
    pub write_cmds: u64,
    pub flush_cmds: u64,
    pub other_cmds: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub errors: u64,
}

/// Counter increment used on the IO path: a plain `Cell` add — no
/// atomics, no locks.
#[inline]
pub fn stat_add(cell: &Cell<u64>, n: u64) {
    cell.set(cell.get() + n);
}

impl QueueStats {
    /// Fresh zeroed counters for queue `qid`.
    pub fn new(qid: u16) -> QueueStats {
        QueueStats {
            qid,
            owner: Cell::new(0),
            read_cmds: Cell::new(0),
            write_cmds: Cell::new(0),
            flush_cmds: Cell::new(0),
            other_cmds: Cell::new(0),
            read_bytes: Cell::new(0),
            write_bytes: Cell::new(0),
            errors: Cell::new(0),
            transport: RefCell::new(None),
        }
    }

    /// Attach a transport-specific stats provider (owning thread; once at
    /// queue install). Reported under `"wr"` in GET_STATS.
    pub fn set_transport(&self, t: Rc<dyn TransportStats>) {
        *self.transport.borrow_mut() = Some(t);
    }

    /// Snapshot the transport-specific counters, if any (owning thread).
    pub fn transport_snapshot(&self) -> Option<Vec<(&'static str, u64)>> {
        self.transport.borrow().as_ref().map(|t| t.snapshot())
    }

    /// Copy out the current values (owning thread only).
    pub fn snapshot(&self) -> QueueStatsSnapshot {
        QueueStatsSnapshot {
            qid: self.qid,
            owner: self.owner.get(),
            read_cmds: self.read_cmds.get(),
            write_cmds: self.write_cmds.get(),
            flush_cmds: self.flush_cmds.get(),
            other_cmds: self.other_cmds.get(),
            read_bytes: self.read_bytes.get(),
            write_bytes: self.write_bytes.get(),
            errors: self.errors.get(),
        }
    }

    /// Zero the counters (owning thread only). Identity (`qid`,
    /// `owner`) is preserved — the queue is still the same queue.
    pub fn reset(&self) {
        self.read_cmds.set(0);
        self.write_cmds.set(0);
        self.flush_cmds.set(0);
        self.other_cmds.set(0);
        self.read_bytes.set(0);
        self.write_bytes.set(0);
        self.errors.set(0);
        if let Some(t) = self.transport.borrow().as_ref() {
            t.reset();
        }
    }
}

impl QueueStatsSnapshot {
    /// Accumulate `other`'s counters; identity fields stay untouched
    /// (the accumulator represents "all retired queues").
    pub fn absorb(&mut self, other: &QueueStatsSnapshot) {
        self.read_cmds += other.read_cmds;
        self.write_cmds += other.write_cmds;
        self.flush_cmds += other.flush_cmds;
        self.other_cmds += other.other_cmds;
        self.read_bytes += other.read_bytes;
        self.write_bytes += other.write_bytes;
        self.errors += other.errors;
    }
}

/// Transport-neutral per-queue context: the slot array plus stats,
/// generic over the per-slot command type `C` (the SQE for NVMe, the
/// request header for NBD). The send list is deliberately absent — its
/// work type belongs to the transport ([`crate::engine::slotq::SendList`]
/// instantiated next to this in the transport's composite).
///
/// The fields are private and [`new`](Self::new) is the only constructor,
/// so the queue depth is the slot count by construction.
pub struct QueueCore<C: Copy> {
    slots: SlotArray<C>,
    qid: u16,
    stats: Rc<QueueStats>,
}

impl<C: Copy> std::fmt::Debug for QueueCore<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueueCore")
            .field("qid", &self.qid)
            .field("sqsize", &self.sqsize())
            .field("slots", &self.slots)
            .field("stats", &self.stats)
            .finish()
    }
}

impl<C: Copy> QueueCore<C> {
    /// Allocate a queue: `sqsize` slots sharing a `pool_bytes` data-buffer
    /// pool, every slot's command stash initialized to `init`.
    pub fn new(qid: u16, sqsize: u16, pool_bytes: usize, init: C) -> Rc<QueueCore<C>> {
        Rc::new(QueueCore {
            slots: SlotArray::new(sqsize, pool_bytes, init),
            qid,
            stats: Rc::new(QueueStats::new(qid)),
        })
    }

    /// The command slots: claim, submit and release tags here
    /// (`core.slots().claim_tag()`).
    pub fn slots(&self) -> &SlotArray<C> {
        &self.slots
    }

    /// Queue depth in entries: the slot count.
    pub fn sqsize(&self) -> u16 {
        self.slots.nslots()
    }

    /// Protocol-assigned queue id, reporting identity only.
    pub fn qid(&self) -> u16 {
        self.qid
    }

    /// Lifetime IO counters, shared with the owning thread's stats list.
    pub fn stats(&self) -> &Rc<QueueStats> {
        &self.stats
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::slotq::SlotState;
    use std::task::Poll;

    #[test]
    fn debug_needs_no_debug_command_type() {
        /// A command type without `Debug`, like a protocol's raw SQE.
        #[derive(Clone, Copy)]
        struct Sqe;
        let q = QueueCore::new(7, 4, 4096, Sqe);
        let tag = q.slots().claim_tag().unwrap();
        q.slots().submit(tag, Sqe);
        let s = format!("{q:?}");
        assert!(
            s.starts_with(
                "QueueCore { qid: 7, sqsize: 4, slots: SlotArray { nslots: 4, executing: 0, \
                 violation: None, .. }, stats: QueueStats {"
            ),
            "{s}"
        );
        assert_eq!(
            format!("{:?}", q.slots().slot(tag)),
            "Slot { state: Ready, data_len: 0, recv_offset: 0, .. }"
        );
    }

    /// The getters report what `new` was given, and the depth is the slot
    /// count: there is no separate depth field to fall out of step.
    #[test]
    fn getters_report_the_constructed_queue() {
        let q = QueueCore::new(9, 6, 4096, 0u64);
        assert_eq!((q.qid(), q.sqsize(), q.slots().nslots()), (9, 6, 6));
        assert_eq!(q.stats().qid, 9);
        assert_eq!(q.slots().free_tags(), 6);
    }

    #[test]
    fn tag_lifecycle() {
        let q = QueueCore::new(1, 4, 4096, 0u64);
        assert_eq!(q.slots().nslots(), q.sqsize());
        // Claim all four tags; the fifth fails.
        let tags: Vec<u16> = (0..4).map(|_| q.slots().claim_tag().unwrap()).collect();
        assert!(q.slots().claim_tag().is_none());
        assert!(!q.slots().idle());

        // Walk one slot through the full lifecycle, including the
        // await_command transition (Ready).
        let tag = tags[0];
        q.slots().submit(tag, 0u64);
        assert_eq!(q.slots().slot(tag).state(), SlotState::Ready);
        {
            let fut = q.slots().await_command(tag);
            let mut fut = std::pin::pin!(fut);
            let waker = std::task::Waker::noop();
            let mut cx = std::task::Context::from_waker(waker);
            let Poll::Ready(_sqe) = fut.as_mut().poll(&mut cx) else {
                panic!("ready slot must dispatch immediately");
            };
        }
        assert_eq!(q.slots().executing(), 1);
        assert!(q.slots().begin_respond(tag));
        assert_eq!(q.slots().executing(), 0);
        assert_eq!(q.slots().slot(tag).state(), SlotState::Responding);
        q.slots().release_tag(tag);
        assert_eq!(q.slots().slot(tag).state(), SlotState::Free);
        assert_eq!(q.slots().free_tags(), 1);
    }

    #[test]
    fn queue_stats_snapshot_and_absorb() {
        let stats = QueueStats::new(3);
        stats.owner.set(7);
        stat_add(&stats.read_cmds, 2);
        stat_add(&stats.read_bytes, 8192);
        stat_add(&stats.errors, 1);
        let snap = stats.snapshot();
        assert_eq!((snap.qid, snap.owner), (3, 7));
        assert_eq!((snap.read_cmds, snap.read_bytes, snap.errors), (2, 8192, 1));

        let mut retired = QueueStatsSnapshot::default();
        retired.absorb(&snap);
        retired.absorb(&snap);
        assert_eq!(retired.read_cmds, 4);
        assert_eq!(retired.read_bytes, 16384);
        assert_eq!(retired.errors, 2);
        // Identity does not aggregate: the accumulator is "all retired
        // queues", not any one of them.
        assert_eq!((retired.qid, retired.owner), (0, 0));

        // Reset zeros the counters but keeps the identity.
        stats.reset();
        let snap = stats.snapshot();
        assert_eq!((snap.qid, snap.owner), (3, 7));
        assert_eq!(
            snap,
            QueueStatsSnapshot {
                qid: 3,
                owner: 7,
                ..QueueStatsSnapshot::default()
            }
        );
    }

    #[test]
    fn queue_core_owns_zeroed_stats() {
        let queue = QueueCore::new(1, 4, 4096, 0u64);
        assert_eq!(
            queue.stats.snapshot(),
            QueueStatsSnapshot {
                qid: 1,
                ..QueueStatsSnapshot::default()
            }
        );
    }
}
