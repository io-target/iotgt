//! Per-thread io_uring reactor and operation futures.
//!
//! One ring per queue thread, created with `SINGLE_ISSUER | DEFER_TASKRUN`.
//! Operations are futures whose state lives in a per-thread slab; the slab
//! key is the io_uring `user_data`. The reactor integrates with a Tokio
//! current-thread runtime via the `on_thread_park` hook: `io_uring_enter`
//! is the park primitive, so submission is batched and the steady-state
//! syscall count approaches zero under load.
//!
//! # Threading model
//!
//! Everything in this crate is deliberately thread-local and `!Send`:
//! a [`QueueRuntime`] owns one reactor and one Tokio current-thread runtime
//! on the thread that created it. The only cross-thread entry point is the
//! [`mailbox`] doorbell.
//!
//! # Cancellation contract
//!
//! Owned-buffer ops ([`ops::read_at`], [`ops::recv`], ...) are safe to drop
//! at any time: the buffer lives in the reactor slab until the kernel's
//! terminal CQE arrives. Raw-pointer ops ([`ops::recv_raw`], ...) require
//! the caller to keep the memory valid until the op completes or the
//! reactor is drained — see the per-function safety docs.
//!
//! # Without a reactor
//!
//! Most functions need a live [`QueueRuntime`] on the calling thread. Without
//! one, [`register_fixed_buffer`] and [`fixed_file_index`] fail with
//! [`RegisterError::NoReactor`], the others with a [`std::io::Error`], and
//! [`fixed_buffers_free`] is 0.
//!
//! # Stability
//!
//! From 0.1.0 on, this crate follows Cargo's rules for semantic versions, with
//! these exceptions, which may change in any release:
//!
//! - what needs the feature `unstable`: `request`, `ops::submit`, and the
//!   protocol of a multishot receive (`ops::recv_multi`, `bufring::RecvChunk`
//!   and the methods of [`bufring::BufRing`] that go with them);
//! - what needs the feature `test-helpers`;
//! - the compio driver, `--cfg iotgt_compio`.
//!
//! The crate `iotgt` turns `unstable` on, so a crate that depends on `iotgt`
//! sees those items too. That is no promise.
//!
//! The stable half of [`bufring::BufRing`] makes a ring, lends its buffers and
//! takes them back. It serves the user of a reader such as `iotgt`'s
//! `StreamReader`. Receiving into a ring is unstable.
//!
//! `libc` 0.2 and Tokio 1 are public dependencies: signatures name `libc`
//! types, and tasks run on Tokio. A release that needs a newer Rust or Linux
//! is a minor one.
//!
//! See `docs/architecture.md` ("Reactor") for the full design.

pub mod bufring;
mod common;
#[cfg(iotgt_compio)]
mod compio;
#[cfg(not(iotgt_compio))]
mod cqe;
// It has no registered files, for which `file` keeps ids.
#[cfg_attr(iotgt_compio, allow(dead_code))]
mod file;
mod fixed;
pub mod mailbox;
mod op;
pub mod ops;
#[cfg(not(iotgt_compio))]
mod probe;
#[cfg(not(iotgt_compio))]
mod reactor;
mod register_error;
#[cfg(feature = "unstable")]
pub mod request;
#[cfg(not(feature = "unstable"))]
mod request;
mod runtime;
pub mod sendbatch;
#[cfg(not(iotgt_compio))]
mod sqe;

// The driver: what turns a request into an operation (`Lower`), how one ends,
// and the reactor. Nothing else here says which driver it is.
#[cfg(iotgt_compio)]
use compio::{cqe, lower::ToCompio as Lower, probe, reactor};
#[cfg(not(iotgt_compio))]
use sqe::ToSqe as Lower;

use std::rc::Rc;

pub use common::{Features, ParkProbe, ReactorStats, RingConfig};
pub use file::BackendFile;
pub use fixed::{FixedBuffer, fixed_buffers_free, register_fixed_buffer};
pub use probe::probe;
pub use reactor::Reactor;
pub use register_error::RegisterError;
pub use runtime::QueueRuntime;

/// Lifetime ring counters of the current thread's reactor.
///
/// Errors if the thread has no live [`QueueRuntime`].
pub fn reactor_stats() -> std::io::Result<ReactorStats> {
    Ok(reactor::Reactor::current()?.stats())
}

/// Zero the current thread's ring counters (the stats-clear path).
///
/// Errors if the thread has no live [`QueueRuntime`].
pub fn reset_reactor_stats() -> std::io::Result<()> {
    reactor::Reactor::current()?.reset_stats();
    Ok(())
}

/// Register a park-probe on the current thread's reactor: a callback run by
/// the park hook before each sleep, letting a transport drain a foreign
/// completion source (e.g. an RDMA CQ) with no fd round-trip while the thread
/// is busy. Return `true` if the probe produced work (park then skips the
/// sleep); returning `false` promises the probe armed its own wakeup first.
/// Dropping the returned [`ParkProbe`] removes the probe; that MUST happen
/// before the resources it polls are torn down. Errors if the thread has no
/// live reactor.
/// With a `spin` predicate, the park hook busy-spins for as long as the
/// predicate returns `true` (poll mode: one core traded for latency, scoped
/// to when IO is actually in flight) instead of sleeping; on `false` the
/// probe must have armed its own wake source.
///
/// # Panics
///
/// If it is called inside a probe or a `spin` predicate.
pub fn add_park_probe(
    probe: Box<dyn Fn() -> bool>,
    spin: Option<Box<dyn Fn() -> bool>>,
) -> std::io::Result<ParkProbe> {
    let reactor = reactor::Reactor::current()?;
    let id = reactor.add_park_probe(probe, spin);
    let reactor = Rc::downgrade(&reactor);
    Ok(ParkProbe { reactor, id })
}

/// Fixed-file table index for `file` on the current thread's reactor, lazily
/// registering it on first use — `Ok(idx)` means disk ops may address `file`
/// via [`ops::BackendFd::Fixed`], an error means use [`ops::BackendFd::Raw`].
/// See [`Reactor::fixed_file_index`].
///
/// As with [`register_fixed_buffer`], the returned index is valid only on the
/// reactor that minted it (the calling thread's); reactor handles are `!Send`,
/// so an index can never reach another thread's ring.
pub fn fixed_file_index(file: &BackendFile) -> Result<u16, RegisterError> {
    reactor::Reactor::current()
        .map_err(|_| RegisterError::NoReactor)?
        .fixed_file_index(file)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::time::Duration;

    use super::{QueueRuntime, ReactorStats, RingConfig, add_park_probe, ops, reactor_stats};

    #[test]
    fn reactor_stats_errors_off_runtime() {
        assert!(reactor_stats().is_err());
    }

    #[test]
    fn reactor_stats_reset_zeroes_counters() {
        let rt = QueueRuntime::new(RingConfig::default()).expect("runtime");
        rt.block_on(async {
            ops::sleep(Duration::from_millis(1))
                .expect("sleep op")
                .await
                .expect("sleep completes");
            assert!(reactor_stats().expect("live").sqes > 0);
            super::reset_reactor_stats().expect("live");
            let after = reactor_stats().expect("live");
            assert_eq!(after, ReactorStats::default(), "{after:?}");
            // Counting resumes from zero.
            ops::sleep(Duration::from_millis(1))
                .expect("sleep op")
                .await
                .expect("sleep completes");
            assert_eq!(reactor_stats().expect("live").sqes, 1);
        });
    }

    #[test]
    fn dropped_park_probe_is_removed() {
        let rt = QueueRuntime::new(RingConfig::default()).expect("runtime");
        rt.block_on(async {
            let park = async || {
                let sleep = ops::sleep(Duration::from_millis(1)).expect("sleep op");
                sleep.await.expect("sleep completes");
            };
            let runs = Rc::new(Cell::new(0));
            let count = Rc::clone(&runs);
            let probe = Box::new(move || {
                count.set(count.get() + 1);
                false
            });
            let probe = add_park_probe(probe, None).expect("live");
            park().await;
            let before = runs.get();
            assert!(before > 0, "the probe never ran");

            drop(probe);
            assert_eq!(Rc::strong_count(&runs), 1, "the closure is still there");
            park().await;
            assert_eq!(runs.get(), before);
        });
    }

    #[test]
    fn park_probe_dropped_after_the_runtime() {
        let rt = QueueRuntime::new(RingConfig::default()).expect("runtime");
        let token = Rc::new(());
        let held = Rc::clone(&token);
        let probe = Box::new(move || {
            let _ = &held;
            false
        });
        let probe = add_park_probe(probe, None).expect("live");
        assert_eq!(Rc::strong_count(&token), 2);

        drop(rt);
        assert_eq!(probe.reactor.strong_count(), 0, "it keeps the reactor");
        assert_eq!(Rc::strong_count(&token), 1, "the closure is still there");
        drop(probe);
    }

    /// No cycle: the probe goes with the reactor.
    #[test]
    fn park_probe_that_owns_itself() {
        let rt = QueueRuntime::new(RingConfig::default()).expect("runtime");
        let own = Rc::new(Cell::new(None));
        let held = Rc::clone(&own);
        let probe = Box::new(move || {
            let _ = &held;
            false
        });
        own.set(Some(add_park_probe(probe, None).expect("live")));
        assert_eq!(Rc::strong_count(&own), 2);

        drop(rt);
        assert_eq!(Rc::strong_count(&own), 1, "the closure leaked");
    }

    /// What a removed probe owned may remove another one.
    #[test]
    fn park_probe_owned_by_another_probe() {
        let rt = QueueRuntime::new(RingConfig::default()).expect("runtime");
        let inner = add_park_probe(Box::new(|| false), None).expect("live");
        let outer = Box::new(move || {
            let _ = &inner;
            false
        });
        drop(add_park_probe(outer, None).expect("live"));
        assert!(rt.reactor().park_probes.borrow().is_empty());
    }
}

/// Compile-fail checks on the shape of the public API. The module exists
/// only while rustdoc collects doctests, so `cargo test` runs these and
/// nothing else sees them. Each block must fail with exactly its error
/// code.
///
/// `GatherBatch::push_raw` is `unsafe`: the kernel reads the pointer it
/// records when the batch is sent.
///
/// ```compile_fail,E0133
/// let mut batch = iotgt_io::sendbatch::GatherBatch::new(4096, 8);
/// let data = [0u8; 4];
/// batch.push_raw(data.as_ptr(), data.len());
/// ```
///
/// Each public item has one path, such as `bufring::BufRing` and
/// `ops::BackendFd`. The crate root does not re-export them.
///
/// ```compile_fail,E0432
/// use iotgt_io::{BufRing, RecvChunk};
/// ```
///
/// ```compile_fail,E0432
/// use iotgt_io::BackendFd;
/// ```
///
/// Releasing a recv-ring borrow is `unsafe`: an extra release hands the buffer
/// back to the kernel while a write still reads it.
///
/// ```compile_fail,E0133
/// fn f(ring: &iotgt_io::bufring::BufRing) { ring.release(0); }
/// ```
///
/// A socket op takes a `SharedFd`, not a raw fd number: its slab entry
/// keeps a clone, so the fd stays open until the op's terminal CQE.
///
/// ```compile_fail,E0308
/// let _ = iotgt_io::ops::recv(0, vec![0u8; 8].into_boxed_slice());
/// ```
///
/// ```compile_fail,E0308
/// fn f(rt: &iotgt_io::QueueRuntime) {
///     let _ = rt.reactor().fixed_file_index(0);
/// }
/// ```
///
/// A `SharedFd` lives on its queue thread: ops on other threads' rings
/// cannot hold it.
///
/// ```compile_fail,E0277
/// fn send<T: Send>() {}
/// send::<iotgt_io::ops::SharedFd>();
/// ```
///
/// Nor does a `ParkProbe` leave its thread: dropping it reaches the reactor.
///
/// ```compile_fail,E0277
/// fn send<T: Send>() {}
/// send::<iotgt_io::ParkProbe>();
/// ```
///
/// Nobody outside can hold the reactor longer than the runtime, register a
/// buffer without a guard, or name a completion.
///
/// ```compile_fail,E0308
/// fn f(rt: &iotgt_io::QueueRuntime) {
///     let _: &std::rc::Rc<iotgt_io::Reactor> = rt.reactor();
/// }
/// ```
///
/// ```compile_fail,E0624
/// fn f(rt: &iotgt_io::QueueRuntime) { rt.reactor().unregister_buffer(0); }
/// ```
///
/// ```compile_fail,E0432
/// use iotgt_io::Completion;
/// ```
///
/// A disk op names a `BackendFd`, which holds no reference, so it is
/// `unsafe`: the caller keeps the file open until the op completes.
///
/// ```compile_fail,E0133
/// let _ = iotgt_io::ops::fsync(iotgt_io::ops::BackendFd::Raw(0), false);
/// ```
///
/// ```compile_fail,E0133
/// let _ = iotgt_io::ops::fallocate(iotgt_io::ops::BackendFd::Raw(0), 0, 0, 0);
/// ```
///
/// ```compile_fail,E0133
/// let _ = iotgt_io::ops::block_discard(iotgt_io::ops::BackendFd::Raw(0), 0, 0);
/// ```
#[cfg(doctest)]
mod api_shape {}

/// Without the feature `unstable`, nothing it holds has a path.
///
/// ```compile_fail,E0603
/// use iotgt_io::request::Read;
/// ```
///
/// ```compile_fail,E0603
/// use iotgt_io::ops::submit;
/// ```
///
/// ```compile_fail,E0432
/// use iotgt_io::ops::{RecvMultiOp, recv_multi};
/// ```
///
/// ```compile_fail,E0432
/// use iotgt_io::bufring::RecvChunk;
/// ```
///
/// ```compile_fail,E0599
/// fn f(ring: &iotgt_io::bufring::BufRing) { unsafe { ring.recv_done(0) } }
/// ```
#[cfg(all(doctest, not(feature = "unstable")))]
mod api_shape_stable {}

/// What `api_shape` checks, for the items behind the feature `unstable`.
///
/// Moving a `BufRing`'s recv bookkeeping is `unsafe`: `StreamReader` turns
/// its offsets into slices, so a wrong call lets safe code read memory that
/// the kernel rewrites.
///
/// ```compile_fail,E0133
/// fn f(ring: &iotgt_io::bufring::BufRing) { ring.recv_advance(0, 1 << 20); }
/// ```
///
/// ```compile_fail,E0133
/// fn f(ring: &iotgt_io::bufring::BufRing) { ring.recv_done(0); }
/// ```
///
/// The request of `ops::recv_multi` is private.
///
/// ```compile_fail,E0603
/// use iotgt_io::request::RecvMulti;
/// ```
///
/// Only this crate can add a request: the trait behind `Request`, which says
/// how the driver does one, has no public path.
///
/// ```compile_fail,E0277
/// struct Mine;
/// impl iotgt_io::request::Request for Mine {
///     type Op = iotgt_io::ops::RawOp;
/// }
/// ```
///
/// ```compile_fail,E0603
/// use iotgt_io::Lower;
/// ```
///
/// Nor can another crate call the method that lowers a request: it would get
/// a value of the driver's own. As stable Rust takes any error for the expected
/// one, the first of the two blocks shows that the rest of the call compiles.
///
/// ```
/// fn f<R: iotgt_io::request::Request>(request: &R) {
///     let _ = unsafe { iotgt_io::ops::submit(request) };
/// }
/// ```
///
/// ```compile_fail,E0624
/// fn f<R: iotgt_io::request::Request>(request: &R) {
#[cfg_attr(not(iotgt_compio), doc = "    let _ = request.sqe();")]
#[cfg_attr(iotgt_compio, doc = "    let _ = request.deadline();")]
/// }
/// ```
///
/// `recv_multi` is `unsafe`: a second consumer of a ring makes its reader turn
/// the wrong bytes into slices.
///
/// ```
/// fn f(fd: &iotgt_io::ops::SharedFd) { let _ = unsafe { iotgt_io::ops::recv_multi(fd, 0) }; }
/// ```
///
/// ```compile_fail,E0133
/// fn f(fd: &iotgt_io::ops::SharedFd) { let _ = iotgt_io::ops::recv_multi(fd, 0); }
/// ```
///
/// `submit` is `unsafe`: it keeps neither the memory nor the fd of a request.
///
/// ```compile_fail,E0133
/// let _ = iotgt_io::ops::submit(&iotgt_io::request::Accept { fd: 0 });
/// ```
#[cfg(all(doctest, feature = "unstable"))]
mod api_shape_unstable {}
