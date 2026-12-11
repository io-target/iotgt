//! The built-in storage backends, each an ordinary implementation of
//! [`crate::engine::backend::Backend`]:
//!
//! - [`NullBackend`]: discards writes, reads zeroes.
//! - [`MemoryBackend`]: RAM-backed, for tests and protocol bring-up.
//! - [`FileBackend`]: a regular file or a block device, with vectored IO
//!   through the queue thread's io_uring; O_DIRECT when the store's
//!   alignment allows it, buffered otherwise.
//!
//! [`AnyBackend`] is the closed enum over them, and what the control
//! plane's backend selection builds (`control::server::build_backend`,
//! feature `control`). Dispatch through it stays monomorphized (no per-IO
//! boxing) while a frontend's namespaces mix kinds. It has no variant for
//! a backend the frontend defines itself: such a frontend wraps
//! `AnyBackend` in an enum of its own, as `examples/custom_backend.rs`
//! shows.

mod file;
mod memory;
mod null;

pub use file::FileBackend;
pub use memory::MemoryBackend;
pub use null::NullBackend;

use crate::engine::backend::{Backend, BackendError, LbaRange, Topology};
use crate::engine::pool::Seg;

/// All compiled-in backends, for heterogeneous namespace maps.
#[derive(Debug)]
pub enum AnyBackend {
    /// See [`NullBackend`].
    Null(NullBackend),
    /// See [`MemoryBackend`].
    Memory(MemoryBackend),
    /// See [`FileBackend`] (regular files and block devices).
    File(FileBackend),
}

impl Backend for AnyBackend {
    fn block_shift(&self) -> u8 {
        match self {
            AnyBackend::Null(b) => b.block_shift(),
            AnyBackend::Memory(b) => b.block_shift(),
            AnyBackend::File(b) => b.block_shift(),
        }
    }

    fn nr_blocks(&self) -> u64 {
        match self {
            AnyBackend::Null(b) => b.nr_blocks(),
            AnyBackend::Memory(b) => b.nr_blocks(),
            AnyBackend::File(b) => b.nr_blocks(),
        }
    }

    fn topology(&self) -> Topology {
        match self {
            AnyBackend::Null(b) => b.topology(),
            AnyBackend::Memory(b) => b.topology(),
            AnyBackend::File(b) => b.topology(),
        }
    }

    async fn read(&self, slba: u64, buf: &mut [u8]) -> Result<(), BackendError> {
        match self {
            AnyBackend::Null(b) => b.read(slba, buf).await,
            AnyBackend::Memory(b) => b.read(slba, buf).await,
            AnyBackend::File(b) => b.read(slba, buf).await,
        }
    }

    async fn write(&self, slba: u64, buf: &[u8]) -> Result<(), BackendError> {
        match self {
            AnyBackend::Null(b) => b.write(slba, buf).await,
            AnyBackend::Memory(b) => b.write(slba, buf).await,
            AnyBackend::File(b) => b.write(slba, buf).await,
        }
    }

    async unsafe fn read_segs(
        &self,
        slba: u64,
        segs: &[Seg],
        total: usize,
        buf_index: Option<u16>,
    ) -> Result<(), BackendError> {
        match self {
            // SAFETY: forwarded verbatim under this fn's own contract.
            AnyBackend::Null(b) => unsafe { b.read_segs(slba, segs, total, buf_index) }.await,
            // SAFETY: forwarded verbatim under this fn's own contract.
            AnyBackend::Memory(b) => unsafe { b.read_segs(slba, segs, total, buf_index) }.await,
            // SAFETY: forwarded verbatim under this fn's own contract.
            AnyBackend::File(b) => unsafe { b.read_segs(slba, segs, total, buf_index) }.await,
        }
    }

    async unsafe fn write_segs(
        &self,
        slba: u64,
        segs: &[Seg],
        total: usize,
        buf_index: Option<u16>,
    ) -> Result<(), BackendError> {
        match self {
            // SAFETY: forwarded verbatim under this fn's own contract.
            AnyBackend::Null(b) => unsafe { b.write_segs(slba, segs, total, buf_index) }.await,
            // SAFETY: forwarded verbatim under this fn's own contract.
            AnyBackend::Memory(b) => unsafe { b.write_segs(slba, segs, total, buf_index) }.await,
            // SAFETY: forwarded verbatim under this fn's own contract.
            AnyBackend::File(b) => unsafe { b.write_segs(slba, segs, total, buf_index) }.await,
        }
    }

    async fn flush(&self) -> Result<(), BackendError> {
        match self {
            AnyBackend::Null(b) => b.flush().await,
            AnyBackend::Memory(b) => b.flush().await,
            AnyBackend::File(b) => b.flush().await,
        }
    }

    async fn discard(&self, ranges: &[LbaRange]) -> Result<(), BackendError> {
        match self {
            AnyBackend::Null(b) => b.discard(ranges).await,
            AnyBackend::Memory(b) => b.discard(ranges).await,
            AnyBackend::File(b) => b.discard(ranges).await,
        }
    }

    async fn write_zeroes(&self, range: LbaRange) -> Result<(), BackendError> {
        match self {
            AnyBackend::Null(b) => b.write_zeroes(range).await,
            AnyBackend::Memory(b) => b.write_zeroes(range).await,
            AnyBackend::File(b) => b.write_zeroes(range).await,
        }
    }
}
