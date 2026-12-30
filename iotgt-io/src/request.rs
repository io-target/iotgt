//! What an operation asks for, without how a driver does it: one plain struct
//! per kind of operation. [`ops::submit`] takes
//! any of them; the other functions in [`ops`] build them.
//!
//! A request owns nothing. Each pointer in it must stay valid, and each fd in
//! it open, until the operation has completed; the function that submits it
//! says who sees to that.
//!
//! A driver may not be able to do a request. Submitting it then returns
//! [`Unsupported`](std::io::ErrorKind::Unsupported).

use std::os::fd::RawFd;

use crate::Lower;
use crate::common::SqeClass;
use crate::op::Start;
use crate::ops::{self, BackendFd};

/// A request that [`ops::submit`] takes: any struct of this module.
///
/// Sealed: only this crate can implement it, or see how a driver does one.
#[allow(private_bounds)] // `Lower` and `Start` are the seal
pub trait Request: Lower {
    /// The future that `submit` returns: of one completion, or a stream of
    /// them for a multishot request.
    type Op: Start;

    /// The counter of [`ReactorStats`](crate::ReactorStats) it is in.
    #[doc(hidden)]
    const CLASS: SqeClass = SqeClass::Other;
}

/// Read `len` bytes at `offset` into `ptr`.
#[derive(Debug, Clone, Copy)]
pub struct Read {
    /// The file.
    pub file: BackendFd,
    /// Where to; exclusively the operation's until it has completed.
    pub ptr: *mut u8,
    /// How many bytes at most.
    pub len: u32,
    /// The byte offset in the file.
    pub offset: u64,
}

impl Request for Read {
    type Op = ops::RawOp;
    const CLASS: SqeClass = SqeClass::Read;
}

/// Write `len` bytes from `ptr` at `offset`.
#[derive(Debug, Clone, Copy)]
pub struct Write {
    /// The file.
    pub file: BackendFd,
    /// The initialized bytes to write.
    pub ptr: *const u8,
    /// How many bytes at most.
    pub len: u32,
    /// The byte offset in the file.
    pub offset: u64,
}

impl Request for Write {
    type Op = ops::RawOp;
    const CLASS: SqeClass = SqeClass::Write;
}

/// Read at `offset` into several buffers.
#[derive(Debug, Clone, Copy)]
pub struct Readv {
    /// The file.
    pub file: BackendFd,
    /// `n` buffers. The array and what it points to must stay valid, and the
    /// buffers exclusively the operation's, until it has completed.
    pub iov: *const libc::iovec,
    /// How many buffers.
    pub n: u32,
    /// The byte offset in the file.
    pub offset: u64,
    /// The flags of `preadv2(2)`, `RWF_*`.
    pub rw_flags: i32,
    /// The registered buffer that every buffer of `iov` lies in, if any.
    #[cfg_attr(all(iotgt_compio, not(feature = "unstable")), allow(dead_code))]
    pub fixed_buf: Option<u16>,
}

impl Request for Readv {
    type Op = ops::RawOp;
    const CLASS: SqeClass = SqeClass::Read;
}

/// Write several buffers at `offset`.
#[derive(Debug, Clone, Copy)]
pub struct Writev {
    /// The file.
    pub file: BackendFd,
    /// `n` buffers of initialized bytes. The array and what it points to must
    /// stay valid until the operation has completed.
    pub iov: *const libc::iovec,
    /// How many buffers.
    pub n: u32,
    /// The byte offset in the file.
    pub offset: u64,
    /// The flags of `pwritev2(2)`, `RWF_*`.
    pub rw_flags: i32,
    /// The registered buffer that every buffer of `iov` lies in, if any.
    #[cfg_attr(all(iotgt_compio, not(feature = "unstable")), allow(dead_code))]
    pub fixed_buf: Option<u16>,
}

impl Request for Writev {
    type Op = ops::RawOp;
    const CLASS: SqeClass = SqeClass::Write;
}

/// Flush a file to stable storage, as `fsync(2)`.
#[derive(Debug, Clone, Copy)]
pub struct Fsync {
    /// The file.
    pub file: BackendFd,
    /// Only the data and what is needed to read it, as `fdatasync(2)`.
    pub datasync: bool,
}

impl Request for Fsync {
    type Op = ops::RawOp;
}

/// Change the space of a file, as `fallocate(2)`.
#[derive(Debug, Clone, Copy)]
pub struct Fallocate {
    /// The file.
    pub file: BackendFd,
    /// `FALLOC_FL_*`.
    pub mode: i32,
    /// The first byte.
    pub offset: u64,
    /// How many bytes.
    pub len: u64,
}

impl Request for Fallocate {
    type Op = ops::RawOp;
}

/// Discard a range of a block device; see
/// [`ops::block_discard`] for its errors.
#[derive(Debug, Clone, Copy)]
pub struct BlockDiscard {
    /// The block device.
    pub file: BackendFd,
    /// The first byte.
    pub offset: u64,
    /// How many bytes.
    pub len: u64,
}

impl Request for BlockDiscard {
    type Op = ops::RawOp;
}

/// Receive at most `len` bytes from a socket into `ptr`.
#[derive(Debug, Clone, Copy)]
pub struct Recv {
    /// The socket.
    pub fd: RawFd,
    /// Where to; exclusively the operation's until it has completed.
    pub ptr: *mut u8,
    /// How many bytes at most.
    pub len: u32,
}

impl Request for Recv {
    type Op = ops::RawOp;
    const CLASS: SqeClass = SqeClass::Recv;
}

/// Receive into the buffers of a `msghdr`. The io_uring driver waits until
/// they are full (`MSG_WAITALL`).
#[derive(Debug, Clone, Copy)]
pub struct RecvMsg {
    /// The socket.
    pub fd: RawFd,
    /// It and all it points to must stay valid, and exclusively the
    /// operation's, until it has completed.
    pub msg: *mut libc::msghdr,
}

impl Request for RecvMsg {
    type Op = ops::RawOp;
    const CLASS: SqeClass = SqeClass::Recv;
}

/// Many completions, each with a buffer of the provided-buffer ring `bgid`.
/// Not public: `ops::recv_multi` is the way to submit it.
#[cfg(feature = "unstable")]
#[derive(Clone, Copy)]
#[cfg_attr(iotgt_compio, allow(dead_code))] // which has no such ring
pub(crate) struct RecvMulti {
    pub fd: RawFd,
    pub bgid: u16,
}

/// Send `len` bytes from `ptr` on a socket.
#[derive(Debug, Clone, Copy)]
pub struct Send {
    /// The socket.
    pub fd: RawFd,
    /// The initialized bytes to send.
    pub ptr: *const u8,
    /// How many bytes at most.
    pub len: u32,
}

impl Request for Send {
    type Op = ops::RawOp;
    const CLASS: SqeClass = SqeClass::Send;
}

/// Send the buffers of a `msghdr`.
#[derive(Debug, Clone, Copy)]
pub struct SendMsg {
    /// The socket.
    pub fd: RawFd,
    /// It and all it points to must stay valid until the operation has
    /// completed.
    pub msg: *const libc::msghdr,
}

impl Request for SendMsg {
    type Op = ops::RawOp;
    const CLASS: SqeClass = SqeClass::Send;
}

/// As [`SendMsg`], without copying the data. It completes twice: with the
/// result of the send, then when the memory is free again.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(all(iotgt_compio, not(feature = "unstable")), allow(dead_code))]
pub struct SendMsgZc {
    /// The socket.
    pub fd: RawFd,
    /// It and all it points to must stay valid until the second completion.
    pub msg: *const libc::msghdr,
}

impl Request for SendMsgZc {
    type Op = ops::SendZcOp;
    const CLASS: SqeClass = SqeClass::Send;
}

/// As [`SendMsgZc`], from a registered buffer.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(all(iotgt_compio, not(feature = "unstable")), allow(dead_code))]
pub struct SendZcVecFixed {
    /// The socket.
    pub fd: RawFd,
    /// `nr_segs` buffers, each inside the registered buffer `buf_index`. The
    /// array and what it points to must stay valid until the second completion.
    pub iov: *const libc::iovec,
    /// How many buffers.
    pub nr_segs: u32,
    /// The registered buffer.
    pub buf_index: u16,
}

impl Request for SendZcVecFixed {
    type Op = ops::SendZcOp;
    const CLASS: SqeClass = SqeClass::Send;
}

/// Accept one connection. Its socket gets `SOCK_CLOEXEC`.
#[derive(Debug, Clone, Copy)]
pub struct Accept {
    /// The listening socket.
    pub fd: RawFd,
}

impl Request for Accept {
    type Op = ops::Accept;
}

/// Accept connections until it fails or is dropped. Their sockets get
/// `SOCK_CLOEXEC`.
#[derive(Debug, Clone, Copy)]
pub struct AcceptMulti {
    /// The listening socket.
    pub fd: RawFd,
}

impl Request for AcceptMulti {
    type Op = ops::AcceptMulti;
}

/// Wait until `fd` is ready.
#[derive(Debug, Clone, Copy)]
pub struct Poll {
    /// What to wait for.
    pub fd: RawFd,
    /// The events of `poll(2)`, such as `POLLIN`.
    pub events: u32,
}

impl Request for Poll {
    type Op = ops::RawOp;
}

/// Complete each time `fd` becomes ready.
#[derive(Debug, Clone, Copy)]
pub struct PollMulti {
    /// What to wait for.
    pub fd: RawFd,
    /// The events of `poll(2)`, such as `POLLIN`.
    pub events: u32,
}

impl Request for PollMulti {
    type Op = ops::PollMulti;
}

/// Wait for some time.
#[derive(Debug, Clone, Copy)]
pub struct Timeout {
    /// How long; must stay valid until the operation has completed.
    pub timespec: *const Timespec,
}

impl Request for Timeout {
    type Op = ops::Sleep;
}

// The largest requests.
const _: () = assert!(size_of::<Readv>() <= 40 && size_of::<Writev>() <= 40);

/// A length of time, as the kernel's `struct __kernel_timespec`: 64-bit fields
/// on every target, unlike `libc::timespec`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Timespec {
    /// Whole seconds.
    pub sec: i64,
    /// Nanoseconds, less than a second.
    pub nsec: i64,
}
