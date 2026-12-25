//! The storage backend abstraction.
//!
//! A backend knows nothing about the wire protocol: it exposes
//! block-addressed read/write/flush/discard/write-zeroes on a
//! fixed-geometry device, and reports failures as a [`BackendError`] that
//! the frontend maps to its own status codes.
//!
//! The trait is open. The `backend` module's null, memory and file
//! backends are ordinary implementations of it, and a frontend may add its
//! own (`examples/custom_backend.rs`). Nothing in the engine, the queue or
//! the harness names a backend type: the frontend owns its backends and
//! calls them from its slot tasks.
//!
//! The IO methods return `impl Future`, so the trait is deliberately not
//! dyn-compatible: an IO through it boxes nothing. A frontend serving
//! several kinds of store dispatches through a closed enum instead. The
//! `backend` module's `AnyBackend` is that enum for the built-in kinds; a
//! frontend with a backend of its own wraps `AnyBackend` in an enum of
//! its own.

use crate::engine::pool::Seg;

#[cfg(feature = "verify")]
mod proof;

/// A contiguous LBA range (discard / write-zeroes).
#[derive(Debug, Clone, Copy)]
#[allow(missing_docs)]
pub struct LbaRange {
    pub slba: u64,
    /// Number of logical blocks (1-based count).
    pub nlb: u32,
}

/// Backend failure. The frontend maps it to its protocol's status (an
/// NVMe status code, an errno, …). It is a [`std::error::Error`], so it
/// also converts with `?` into `Box<dyn Error>` or, through
/// `io::Error::other`, an `io::Error`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendError {
    /// Access beyond end of device.
    OutOfRange,
    /// Out of space (thin backing store).
    NoSpace,
    /// Operation not supported by this backend.
    Unsupported,
    /// IO error (errno).
    Io(i32),
}

impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BackendError::OutOfRange => f.write_str("access beyond the end of the device"),
            BackendError::NoSpace => f.write_str("backing store out of space"),
            BackendError::Unsupported => f.write_str("operation not supported by this backend"),
            // The OS's text for the errno, e.g. "Input/output error (os error 5)".
            BackendError::Io(errno) => write!(
                f,
                "backend I/O error: {}",
                std::io::Error::from_raw_os_error(*errno)
            ),
        }
    }
}

impl std::error::Error for BackendError {}

/// A store's IO topology beneath the logical block, in bytes (0 = unknown
/// / not applicable), for the frontend to pass on to hosts as atomic-write
/// and optimal-IO hints. `iotgt-nvme`'s Identify Namespace, for one, fills
/// NAWUN/NAWUPF, NPWG/NPWA, NPDG/NPDA and NOWS from it the way
/// `nvmet_bdev_set_limits` does, so a 512e drive's 4 KiB physical block
/// reaches the host's `physical_block_size`/`io_min` instead of the host
/// assuming physical == logical. Only block devices
/// report one; files and memory leave it default, as nvmet's file backend
/// leaves the fields zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Topology {
    /// Physical block size (`BLKPBSZGET`).
    pub physical_block: u32,
    /// Minimum IO the device serves without read-modify-write (`BLKIOMIN`).
    pub io_min: u32,
    /// Optimal IO size (`BLKIOOPT`).
    pub io_opt: u32,
    /// Discard granularity (`queue/discard_granularity`).
    pub discard_granularity: u32,
}

/// Block storage provider for one namespace.
///
/// All methods take `&self`: one backend is shared by every queue thread
/// that serves its namespace (each thread holds its own handle), so
/// implementations must be `Send + Sync` and internally either lock-free
/// or thread-local.
///
/// An implementation supplies the geometry ([`Self::block_shift`],
/// [`Self::nr_blocks`]) and [`Self::read`], [`Self::write`],
/// [`Self::flush`] and [`Self::write_zeroes`]. The rest have defaults:
/// [`Self::topology`] reports none, [`Self::discard`] accepts the hint and
/// does nothing, [`Self::check_range`] bounds-checks against
/// [`Self::nr_blocks`], and [`Self::read_segs`] / [`Self::write_segs`]
/// issue one [`Self::read`] / [`Self::write`] per segment (override those
/// two for vectored or fixed-buffer IO). The IO methods return
/// `impl Future`, so the trait is not dyn-compatible; see the module docs.
pub trait Backend: Send + Sync + 'static {
    /// log2 of the logical block size (9 = 512B, 12 = 4K).
    fn block_shift(&self) -> u8;

    /// Device capacity in logical blocks.
    fn nr_blocks(&self) -> u64;

    /// IO topology beneath the logical block, if the store has one.
    fn topology(&self) -> Topology {
        Topology::default()
    }

    /// Read `buf.len()` bytes starting at logical block `slba`.
    fn read(&self, slba: u64, buf: &mut [u8]) -> impl Future<Output = Result<(), BackendError>>;

    /// Write `buf.len()` bytes starting at logical block `slba`.
    fn write(&self, slba: u64, buf: &[u8]) -> impl Future<Output = Result<(), BackendError>>;

    /// Read `total` bytes starting at logical block `slba` into `segs`,
    /// filling segments in order. Default: one [`Self::read`] per segment;
    /// backends that support vectored IO override with a single op.
    ///
    /// `buf_index` is the io_uring fixed-buffer index covering `segs` when
    /// they are a registered pool lease (`None` otherwise); a vectored
    /// backend may issue `READV_FIXED` against it. The default ignores it.
    /// The index is meaningful only on the lease's owning queue thread — the
    /// thread whose reactor registered it and on which this op runs — which
    /// the task-per-tag model guarantees.
    ///
    /// # Safety
    /// Every [`Seg`] must point at memory that stays valid and exclusively
    /// borrowed until the returned future completes — and, if the future is
    /// dropped before completion, until the queue's teardown quiesce has
    /// proved no op still references it (raw io_uring ops keep only the SQE
    /// alive, not the memory).
    ///
    /// Calling it outside an `unsafe` block does not compile:
    ///
    /// ```compile_fail,E0133
    /// use iotgt::engine::{backend::Backend, pool::Seg};
    /// async fn f<B: Backend>(b: &B, segs: &[Seg]) {
    ///     let _ = b.read_segs(0, segs, 0, None).await;
    /// }
    /// ```
    unsafe fn read_segs(
        &self,
        slba: u64,
        segs: &[Seg],
        total: usize,
        buf_index: Option<u16>,
    ) -> impl Future<Output = Result<(), BackendError>> {
        let _ = buf_index;
        async move {
            let mut remaining = total;
            let mut cur = slba;
            for seg in segs {
                if remaining == 0 {
                    break;
                }
                let take = remaining.min(seg.len);
                // SAFETY: the caller of `read_segs` guarantees (fn contract)
                // `seg` is valid and exclusively borrowed for `seg.len`
                // bytes until this future completes or teardown quiesces.
                let s = unsafe { std::slice::from_raw_parts_mut(seg.ptr, take) };
                self.read(cur, s).await?;
                cur += (take as u64) >> self.block_shift();
                remaining -= take;
            }
            Ok(())
        }
    }

    /// Write `total` bytes drawn from `segs` (in order) starting at logical
    /// block `slba`. Default: one [`Self::write`] per segment; backends that
    /// support vectored IO override with a single op. `buf_index` is as in
    /// [`Self::read_segs`]; the default ignores it.
    ///
    /// # Safety
    /// As [`Self::read_segs`] (the buffers are read only).
    unsafe fn write_segs(
        &self,
        slba: u64,
        segs: &[Seg],
        total: usize,
        buf_index: Option<u16>,
    ) -> impl Future<Output = Result<(), BackendError>> {
        let _ = buf_index;
        async move {
            let mut remaining = total;
            let mut cur = slba;
            for seg in segs {
                if remaining == 0 {
                    break;
                }
                let take = remaining.min(seg.len);
                // SAFETY: the caller of `write_segs` guarantees (fn contract)
                // `seg` is valid for `seg.len` bytes until this future
                // completes or teardown quiesces.
                let s = unsafe { std::slice::from_raw_parts(seg.ptr, take) };
                self.write(cur, s).await?;
                cur += (take as u64) >> self.block_shift();
                remaining -= take;
            }
            Ok(())
        }
    }

    /// Persist completed writes.
    fn flush(&self) -> impl Future<Output = Result<(), BackendError>>;

    /// Deallocate ranges (DSM AD). Default: accepted no-op, per spec
    /// (deallocate is a hint).
    fn discard(&self, ranges: &[LbaRange]) -> impl Future<Output = Result<(), BackendError>> {
        let _ = ranges;
        async { Ok(()) }
    }

    /// Write zeroes without data transfer.
    fn write_zeroes(&self, range: LbaRange) -> impl Future<Output = Result<(), BackendError>>;

    /// Bounds-check an LBA range against the device.
    fn check_range(&self, slba: u64, nlb: u64) -> Result<(), BackendError> {
        if !range_fits(slba, nlb, self.nr_blocks()) {
            return Err(BackendError::OutOfRange);
        }
        Ok(())
    }
}

/// Whether the `nlb` blocks from `slba` on end within a device of
/// `nr_blocks`.
#[cfg_attr(feature = "verify", vstd::prelude::verus_spec(fits => ensures fits == proof::in_device(slba, nlb, nr_blocks)))]
fn range_fits(slba: u64, nlb: u64, nr_blocks: u64) -> bool {
    match slba.checked_add(nlb) {
        Some(end) => end <= nr_blocks,
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{BackendError, range_fits};

    /// Linux EIO, spelled out: `engine` takes no external crate, so no `libc`.
    const EIO: i32 = 5;

    #[test]
    fn range_fits_up_to_the_last_block() {
        assert!(range_fits(8, 8, 100));
        assert!(range_fits(92, 8, 100));
        assert!(!range_fits(93, 8, 100));
        assert!(!range_fits(u64::MAX, 1, u64::MAX));
    }

    #[test]
    fn backend_error_displays_each_variant() {
        assert_eq!(
            BackendError::OutOfRange.to_string(),
            "access beyond the end of the device"
        );
        assert_eq!(
            BackendError::NoSpace.to_string(),
            "backing store out of space"
        );
        assert_eq!(
            BackendError::Unsupported.to_string(),
            "operation not supported by this backend"
        );
        let io = BackendError::Io(EIO).to_string();
        assert!(io.starts_with("backend I/O error: "), "{io}");
        assert!(io.ends_with("(os error 5)"), "{io}");
    }

    #[test]
    fn backend_error_converts_with_question_mark() {
        /// A backend op as a frontend sees it.
        fn op(err: BackendError) -> Result<(), BackendError> {
            Err(err)
        }
        fn boxed() -> Result<(), Box<dyn std::error::Error>> {
            op(BackendError::NoSpace)?;
            Ok(())
        }
        fn io() -> std::io::Result<()> {
            op(BackendError::Unsupported).map_err(std::io::Error::other)?;
            Ok(())
        }
        assert_eq!(
            boxed().unwrap_err().to_string(),
            "backing store out of space"
        );
        let err = io().unwrap_err();
        assert_eq!(
            err.get_ref().and_then(|e| e.downcast_ref::<BackendError>()),
            Some(&BackendError::Unsupported)
        );
    }
}
