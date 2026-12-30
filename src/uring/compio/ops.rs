//! The compio ops that do our requests, where compio has none that fits, and
//! the caller's memory as compio's buffers.

use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, RawFd};
use std::task::Poll;

use compio_buf::{IoBuf, IoBufMut, SetLen};
use compio_driver::op::Interest;
use compio_driver::{Decision, OpCode, OpType};

use crate::uring::compio::reactor::More;

/// An fd by number. The op's slab entry keeps it open.
#[derive(Clone, Copy)]
pub(super) struct Fd(pub(super) RawFd);

impl AsFd for Fd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the op's slab entry, or the caller of a raw op, keeps the fd
        // open until compio has dropped the op, and this value with it.
        unsafe { BorrowedFd::borrow_raw(self.0) }
    }
}

/// Memory that an op reads from. It stays valid until compio has dropped the
/// op: the slab entry owns it, or the caller of a raw op promises it.
pub(super) struct Source {
    pub(super) ptr: *const u8,
    pub(super) len: u32,
}

impl IoBuf for Source {
    fn as_init(&self) -> &[u8] {
        if self.len == 0 {
            return &[]; // `ptr` may be null
        }
        // SAFETY: see the type; whoever built the request also promises that
        // the bytes are initialized and that nobody writes to them.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len as usize) }
    }
}

/// Memory that an op writes to; as [`Source`], and nobody else uses it.
pub(super) struct Target {
    pub(super) ptr: *mut u8,
    pub(super) len: u32,
}

impl IoBuf for Target {
    fn as_init(&self) -> &[u8] {
        &[]
    }
}

impl SetLen for Target {
    // The result of the op says how much was written.
    unsafe fn set_len(&mut self, _: usize) {}
}

impl IoBufMut for Target {
    fn as_uninit(&mut self) -> &mut [MaybeUninit<u8>] {
        if self.len == 0 {
            return &mut []; // `ptr` may be null
        }
        // SAFETY: see the type.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.cast(), self.len as usize) }
    }
}

/// The result of a system call that returns -1 on failure.
pub(super) fn check(res: impl TryInto<usize>) -> io::Result<usize> {
    res.try_into().map_err(|_| io::Error::last_os_error())
}

/// Calls `call` once `fd` is ready for `interest`, again and again while it
/// returns `WouldBlock`. `call` itself must not block. As compio's own ops, it
/// tries first and waits only if it has to.
pub(super) struct Wait<F> {
    pub(super) fd: RawFd,
    pub(super) interest: Interest,
    pub(super) call: F,
    /// For a multishot op: where each success goes. The op then goes on until
    /// it fails or is cancelled.
    pub(super) more: Option<More>,
}

impl<F: FnMut() -> io::Result<usize>> Wait<F> {
    fn run(&mut self) -> Poll<io::Result<usize>> {
        loop {
            match ((self.call)(), &self.more) {
                (Err(e), _) if e.kind() == io::ErrorKind::WouldBlock => return Poll::Pending,
                (Err(e), _) if e.kind() == io::ErrorKind::Interrupted => {}
                (Ok(n), Some(more)) => more.push(n),
                (res, _) => return Poll::Ready(res),
            }
        }
    }
}

// SAFETY: `op_type` names the fd that `pre_submit` waits for.
unsafe impl<F: FnMut() -> io::Result<usize>> OpCode for Wait<F> {
    type Control = ();

    fn pre_submit(&mut self, (): &mut ()) -> io::Result<Decision> {
        match self.run() {
            Poll::Pending => Ok(Decision::wait_for(self.fd, self.interest)),
            Poll::Ready(res) => res.map(Decision::Completed),
        }
    }

    fn op_type(&mut self, (): &mut ()) -> Option<OpType> {
        Some(OpType::fd(self.fd))
    }

    fn operate(&mut self, (): &mut ()) -> Poll<io::Result<usize>> {
        self.run()
    }
}

/// One blocking call on compio's thread pool. Whatever `call` points to
/// follows the rule of [`Source`] and [`Target`].
pub(super) struct Blocking<F>(pub(super) F);

// SAFETY: it never waits for an fd, so it needs no `op_type`.
unsafe impl<F: FnMut() -> io::Result<usize>> OpCode for Blocking<F> {
    type Control = ();

    fn pre_submit(&mut self, (): &mut ()) -> io::Result<Decision> {
        Ok(Decision::Blocking)
    }

    fn operate(&mut self, (): &mut ()) -> Poll<io::Result<usize>> {
        loop {
            match (self.0)() {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                res => return Poll::Ready(res),
            }
        }
    }
}
