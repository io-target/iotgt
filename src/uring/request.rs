//! What an op asks for, without how io_uring does it: one struct per kind of
//! operation, built by the constructors in [`ops`](crate::uring::ops).
//! `sqe.rs` turns each into an SQE.
//!
//! A request owns no memory. Each pointer follows the contract of the
//! constructor that built the request; what the op itself keeps alive,
//! buffers and fd, is in its slab entry.

use std::os::fd::RawFd;

use crate::uring::ops::BackendFd;

#[derive(Clone, Copy)]
pub(in crate::uring) struct Read {
    pub file: BackendFd,
    pub ptr: *mut u8,
    pub len: u32,
    pub offset: u64,
}

#[derive(Clone, Copy)]
pub(in crate::uring) struct Write {
    pub file: BackendFd,
    pub ptr: *const u8,
    pub len: u32,
    pub offset: u64,
}

/// With `fixed_buf`, every iovec lies inside that registered buffer.
#[derive(Clone, Copy)]
pub(in crate::uring) struct Readv {
    pub file: BackendFd,
    pub iov: *const libc::iovec,
    pub n: u32,
    pub offset: u64,
    pub rw_flags: i32,
    pub fixed_buf: Option<u16>,
}

/// `fixed_buf` as for `Readv`.
#[derive(Clone, Copy)]
pub(in crate::uring) struct Writev {
    pub file: BackendFd,
    pub iov: *const libc::iovec,
    pub n: u32,
    pub offset: u64,
    pub rw_flags: i32,
    pub fixed_buf: Option<u16>,
}

#[derive(Clone, Copy)]
pub(in crate::uring) struct Fsync {
    pub file: BackendFd,
    pub datasync: bool,
}

#[derive(Clone, Copy)]
pub(in crate::uring) struct Fallocate {
    pub file: BackendFd,
    pub mode: i32,
    pub offset: u64,
    pub len: u64,
}

#[derive(Clone, Copy)]
pub(in crate::uring) struct BlockDiscard {
    pub file: BackendFd,
    pub offset: u64,
    pub len: u64,
}

#[derive(Clone, Copy)]
pub(in crate::uring) struct Recv {
    pub fd: RawFd,
    pub ptr: *mut u8,
    pub len: u32,
}

/// Waits until the iovecs are full (`MSG_WAITALL`).
#[derive(Clone, Copy)]
pub(in crate::uring) struct RecvMsg {
    pub fd: RawFd,
    pub msg: *mut libc::msghdr,
}

/// Many completions, each with a buffer of the provided-buffer ring `bgid`.
#[derive(Clone, Copy)]
pub(in crate::uring) struct RecvMulti {
    pub fd: RawFd,
    pub bgid: u16,
}

#[derive(Clone, Copy)]
pub(in crate::uring) struct Send {
    pub fd: RawFd,
    pub ptr: *const u8,
    pub len: u32,
}

#[derive(Clone, Copy)]
pub(in crate::uring) struct SendMsg {
    pub fd: RawFd,
    pub msg: *const libc::msghdr,
}

/// Two completions: the send result, then whether the data was copied.
#[derive(Clone, Copy)]
pub(in crate::uring) struct SendMsgZc {
    pub fd: RawFd,
    pub msg: *const libc::msghdr,
}

/// As `SendMsgZc`; every segment lies inside registered buffer `buf_index`.
#[derive(Clone, Copy)]
pub(in crate::uring) struct SendZcVecFixed {
    pub fd: RawFd,
    pub iov: *const libc::iovec,
    pub nr_segs: u32,
    pub buf_index: u16,
}

#[derive(Clone, Copy)]
pub(in crate::uring) struct Accept {
    pub fd: RawFd,
    pub multi: bool,
}

#[derive(Clone, Copy)]
pub(in crate::uring) struct Poll {
    pub fd: RawFd,
    pub events: u32,
    pub multi: bool,
}

#[derive(Clone, Copy)]
pub(in crate::uring) struct Timeout {
    pub timespec: *const Timespec,
}

// The largest requests.
const _: () = assert!(size_of::<Readv>() <= 40 && size_of::<Writev>() <= 40);

/// The kernel's `struct __kernel_timespec`: 64-bit fields on every target,
/// unlike `libc::timespec`.
#[repr(C)]
pub(in crate::uring) struct Timespec {
    pub(in crate::uring) sec: i64,
    pub(in crate::uring) nsec: i64,
}
