//! Protocol-neutral storage-target engine on io_uring.
//!
//! The pieces a storage frontend (NVMe/TCP, NVMe/RDMA, a future NBD)
//! composes, one module each:
//!
//! - [`engine`]: the queue engine — command-slot array with one task per
//!   tag, shared buffer pool, connection permits, the
//!   [`engine::backend::Backend`] trait, the generic per-connection
//!   context. No IO, no dependencies.
//! - [`uring`]: the per-thread io_uring reactor and op futures under a
//!   Tokio current-thread runtime, plus the cross-thread mailbox.
//! - [`cpus`]: locality-aware even CPU grouping for IO-thread pinning.
//! - [`stream`]: the ZC-aware gather-send harness and ring reader shared by
//!   stream transports.
//! - [`queue`]: the transport-shared queue lifetime — arena install, one
//!   task per command slot, drain-or-leak teardown.
//! - [`backend`]: the storage backends (null, memory, file / block device).
//! - `control` (feature `control`): the Unix-socket JSON control API and
//!   backend selection.
//! - `harness` (feature `harness`): the queue-thread pool, connection
//!   routing, stats and CPU pinning, generic over a transport.
//! - `rdma` (feature `rdma`): the protocol-neutral RDMA verbs / RDMA-CM
//!   layer — CM connection management, reactor-driven CQ reaping,
//!   work-request helpers and statistics. Needs the system rdma-core.
//!
//! The modules keep the dependency DAG their crate boundaries used to
//! enforce: `engine`, `uring` and `cpus` import no sibling; `stream`,
//! `queue`, `backend` and `rdma` build on `engine` + `uring`; `control` on
//! `engine`, `backend` and `cpus`; `harness` on `engine`, `uring`, `cpus`
//! and `control`. `tests/layering.rs` checks it, and that `engine` stays
//! free of external crates (but `vstd`, for the internal feature
//! `verify`). Module internals are sealed with `pub(in crate::<module>)`;
//! `pub(crate)` is kept for the few items one sibling module provides to
//! another.

pub mod backend;
#[cfg(feature = "control")]
pub mod control;
pub mod cpus;
pub mod engine;
#[cfg(feature = "harness")]
pub mod harness;
pub mod queue;
#[cfg(feature = "rdma")]
pub mod rdma;
pub mod stream;
pub mod uring;

/// Compile-fail checks on the shape of the public API. The module exists
/// only while rustdoc collects doctests, so `cargo test` runs these and
/// nothing else sees them. Each block must fail with exactly its error
/// code.
///
/// `GatherBatch::push_raw` is `unsafe`: the kernel reads the pointer it
/// records when the batch is sent.
///
/// ```compile_fail,E0133
/// let mut batch = iotgt::uring::sendbatch::GatherBatch::new(4096, 8);
/// let data = [0u8; 4];
/// batch.push_raw(data.as_ptr(), data.len());
/// ```
///
/// Each public item has one path: `engine::backend::Backend`,
/// `engine::slotq::SlotState`, `uring::bufring::BufRing`,
/// `uring::ops::BackendFd`. No parent module re-exports them.
///
/// ```compile_fail,E0432
/// use iotgt::engine::{Backend, BackendError, LbaRange, Topology};
/// ```
///
/// ```compile_fail,E0432
/// use iotgt::engine::queue::{Slot, SlotState};
/// ```
///
/// ```compile_fail,E0432
/// use iotgt::uring::{BufRing, RecvChunk};
/// ```
///
/// ```compile_fail,E0432
/// use iotgt::uring::BackendFd;
/// ```
///
/// `QueueCore` is not a smart pointer: slot methods are called on
/// `slots()`, and the slot count is read as `sqsize()` or
/// `slots().nslots()`.
///
/// ```compile_fail,E0599
/// let core = iotgt::engine::queue::QueueCore::new(1, 4, 4096, 0u64);
/// let _ = core.claim_tag();
/// ```
///
/// ```compile_fail,E0616
/// let core = iotgt::engine::queue::QueueCore::new(1, 4, 4096, 0u64);
/// let _ = core.slots().nslots;
/// ```
///
/// `QueueCore`'s fields are private and `new` is its only constructor, so
/// its depth is its slot count by construction.
///
/// ```compile_fail,E0451
/// use std::rc::Rc;
/// use iotgt::engine::queue::{QueueCore, QueueStats};
/// use iotgt::engine::slotq::SlotArray;
/// let slots = SlotArray::new(4, 4096, 0u64);
/// let _ = QueueCore { slots, qid: 1, stats: Rc::new(QueueStats::new(1)) };
/// ```
///
/// ```compile_fail,E0616
/// let core = iotgt::engine::queue::QueueCore::new(1, 4, 4096, 0u64);
/// let _ = core.qid;
/// ```
///
/// A `BufRing`'s recv bookkeeping is crate-private: `StreamReader` turns
/// its offsets into slices, so it must be the only code that moves them.
/// Each block names one item.
///
/// ```compile_fail,E0624
/// fn f(ring: &iotgt::uring::bufring::BufRing) { ring.recv_advance(0, 1 << 20); }
/// ```
///
/// ```compile_fail,E0624
/// fn f(ring: &iotgt::uring::bufring::BufRing) { ring.recv_done(0); }
/// ```
///
/// ```compile_fail,E0624
/// fn f(ring: &iotgt::uring::bufring::BufRing) -> usize { ring.recv_off(0) }
/// ```
///
/// ```compile_fail,E0624
/// fn f(ring: &iotgt::uring::bufring::BufRing) -> u64 { ring.provide_gen() }
/// ```
///
/// ```compile_fail,E0624
/// fn f(ring: &iotgt::uring::bufring::BufRing) { drop(ring.wait_for_provide(0)); }
/// ```
///
/// ```compile_fail,E0624
/// fn f(ring: &iotgt::uring::bufring::BufRing) -> u16 { ring.bgid() }
/// ```
///
/// ```compile_fail,E0603
/// let _ = iotgt::uring::ops::recv_multi(0, 0);
/// ```
///
/// ```compile_fail,E0603
/// use iotgt::uring::ops::RecvMultiOp;
/// ```
///
/// ```compile_fail,E0603
/// use iotgt::uring::bufring::RecvChunk;
/// ```
///
/// ```compile_fail,E0603
/// use iotgt::uring::request::RecvMulti;
/// ```
///
/// Only this crate can add a request: the trait behind `Request`, which says
/// how the driver does one, has no public path.
///
/// ```compile_fail,E0277
/// struct Mine;
/// impl iotgt::uring::request::Request for Mine {
///     type Op = iotgt::uring::ops::RawOp;
/// }
/// ```
///
/// ```compile_fail,E0603
/// use iotgt::uring::Lower;
/// ```
///
/// `submit` is `unsafe`: it keeps neither the memory nor the fd of a request.
///
/// ```compile_fail,E0133
/// let _ = iotgt::uring::ops::submit(&iotgt::uring::request::Accept { fd: 0 });
/// ```
///
/// Releasing a recv-ring borrow is `unsafe`, on the ring and through the
/// engine's `RingProvider` seam: an extra release hands the buffer back to
/// the kernel while a write still reads it.
///
/// ```compile_fail,E0133
/// fn f(ring: &iotgt::uring::bufring::BufRing) { ring.release(0); }
/// ```
///
/// ```compile_fail,E0133
/// fn f(p: &dyn iotgt::engine::pool::RingProvider) { p.release(0); }
/// ```
///
/// A socket op takes a `SharedFd`, not a raw fd number: its slab entry
/// keeps a clone, so the fd stays open until the op's terminal CQE.
///
/// ```compile_fail,E0308
/// let _ = iotgt::uring::ops::recv(0, vec![0u8; 8].into_boxed_slice());
/// ```
///
/// ```compile_fail,E0308
/// fn f(rt: &iotgt::uring::QueueRuntime) {
///     let _ = rt.reactor().fixed_file_index(0);
/// }
/// ```
///
/// A `SharedFd` lives on its queue thread: ops on other threads' rings
/// cannot hold it.
///
/// ```compile_fail,E0277
/// fn send<T: Send>() {}
/// send::<iotgt::uring::ops::SharedFd>();
/// ```
///
/// A disk op names a `BackendFd`, which holds no reference, so it is
/// `unsafe`: the caller keeps the file open until the op completes.
///
/// ```compile_fail,E0133
/// let _ = iotgt::uring::ops::fsync(iotgt::uring::ops::BackendFd::Raw(0), false);
/// ```
///
/// ```compile_fail,E0133
/// let _ = iotgt::uring::ops::fallocate(iotgt::uring::ops::BackendFd::Raw(0), 0, 0, 0);
/// ```
///
/// ```compile_fail,E0133
/// let _ = iotgt::uring::ops::block_discard(iotgt::uring::ops::BackendFd::Raw(0), 0, 0);
/// ```
#[cfg_attr(
    feature = "control",
    doc = r#"
The control server's plumbing is the harness's, not part of the API: only
`CtlOps`, `Response` and backend selection are public.

```compile_fail,E0603
use iotgt::control::server::serve;
```

```compile_fail,E0603
use iotgt::control::server::CtlState;
```

```compile_fail,E0603
use iotgt::control::server::StatsSource;
```
"#
)]
#[cfg_attr(
    feature = "rdma",
    doc = r#"
`rdma::wr::post_sge_runs` is `unsafe`: the HCA moves data to and from the
memory its SGEs name after the call returns.

```compile_fail,E0133
use iotgt::rdma::rdma_mummy_sys::ibv_sge;
use iotgt::rdma::sideway::ibverbs::queue_pair::PostSendGuard;
use iotgt::rdma::wr::{post_sge_runs, SgeOp};

fn post<G: PostSendGuard>(g: &mut G, sges: &[ibv_sge]) -> u64 {
    post_sge_runs(g, 0, SgeOp::Read, 0, 0, 0, sges)
}
```
"#
)]
#[cfg(doctest)]
mod api_shape {}
