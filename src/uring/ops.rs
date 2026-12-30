//! Operation constructors and their futures.
//!
//! A constructor says what it wants as a [`Request`]; the driver knows how to
//! do it. [`submit`] takes any request.
//!
//! Owned-buffer ops move a `Box<[u8]>` into the reactor for the op's
//! lifetime and hand it back on completion — safe under arbitrary future
//! cancellation, used by the control path and tests. Raw ops carry only a
//! pointer and are the hot-path variants for queue-slot buffers; see their
//! safety contracts.
//!
//! The fd an op names is kept the same way. Socket-side ops take a
//! [`SharedFd`] and keep a clone of it in the slab entry until the terminal
//! CQE, so they stay safe under cancellation. Disk ops take a [`BackendFd`],
//! which keeps nothing open, so they are `unsafe`.

use std::future::Future;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use crate::uring::Lower;
use crate::uring::common::SqeClass;
use crate::uring::op::{MsgResources, MultiOp, Op, Resources, Start};
use crate::uring::request::{self, Request, Timespec};

/// A socket or other fd that ring ops keep open until the kernel is done
/// with it.
///
/// An SQE names its fd by number, and the reactor submits SQEs when the
/// thread parks, after the op's constructor has returned. If the fd were
/// closed before then, another thread could be given its number, and the
/// op would read, write or accept on that file instead. So each op that
/// takes a `SharedFd` keeps a clone in its reactor slab entry, and the fd
/// closes when the last clone drops. The clone is held until the op's
/// terminal CQE rather than only until submission, after which the kernel
/// holds its own reference: that bound needs no hook in the submit path.
///
/// Cloning bumps a non-atomic count, so a `SharedFd` stays on its queue
/// thread (it is not `Send`): build it there, from the `OwnedFd`, socket
/// or file the thread was handed.
///
/// # Cost
///
/// Holding the fd adds runtime work to every op that takes a `SharedFd`:
///
/// - a count increment when the op is built and a decrement when its slab
///   entry is freed (atomic for the mailbox doorbell and the CM event
///   channel, which other threads share; non-atomic otherwise);
/// - one extra load, through the pointer, to put the fd number in the SQE;
/// - a 16-byte slot in every slab entry, disk ops' included (104 bytes,
///   from 88).
///
/// `docs/architecture.md` (section 4) records the measured effect.
///
/// ```
/// use std::os::fd::AsRawFd;
/// use iotgt::uring::ops::SharedFd;
///
/// let (a, _b) = std::os::unix::net::UnixStream::pair()?;
/// let fd = SharedFd::new(a);
/// let op_handle = fd.clone(); // what an op keeps; same fd
/// assert_eq!(op_handle.as_raw_fd(), fd.as_raw_fd());
/// # Ok::<(), std::io::Error>(())
/// ```
#[derive(Clone)]
pub struct SharedFd(FdOwner);

#[derive(Clone)]
enum FdOwner {
    /// Owned by this queue thread alone.
    Local(Rc<OwnedFd>),
    /// Also held by other threads (a mailbox doorbell, a CM event channel).
    Shared(Arc<OwnedFd>),
}

impl SharedFd {
    /// Take ownership of `fd`: an `OwnedFd`, or a socket or file that
    /// converts into one.
    pub fn new(fd: impl Into<OwnedFd>) -> SharedFd {
        SharedFd(FdOwner::Local(Rc::new(fd.into())))
    }

    /// Share an fd that other threads also hold. Each op's clone is an
    /// atomic increment, so this is for control-path fds only.
    pub fn from_arc(fd: Arc<OwnedFd>) -> SharedFd {
        SharedFd(FdOwner::Shared(fd))
    }
}

impl AsFd for SharedFd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match &self.0 {
            FdOwner::Local(fd) => fd.as_fd(),
            FdOwner::Shared(fd) => fd.as_fd(),
        }
    }
}

impl AsRawFd for SharedFd {
    fn as_raw_fd(&self) -> RawFd {
        self.as_fd().as_raw_fd()
    }
}

impl std::fmt::Debug for SharedFd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SharedFd").field(&self.as_raw_fd()).finish()
    }
}

/// A disk op's file target: a raw fd, or a registered fixed-file table index.
///
/// Mirrors the fixed-buffer pattern: the backend best-effort registers its
/// [`BackendFile`](crate::uring::BackendFile) once per thread in the
/// reactor's fixed-file table and addresses it by index (`Fixed`) so
/// the kernel skips the per-IO fd lookup; `Raw` is the plain non-registered
/// fallback.
///
/// Unlike [`SharedFd`], a `BackendFd` keeps nothing open: backends are
/// shared across queue threads, and a refcount per IO would be an atomic
/// one. So every op that takes one is `unsafe`, under this contract: a
/// `Raw` fd must stay open until the op's terminal CQE (later than its
/// future's drop, if the future is dropped early), and a `Fixed` index must
/// name, in the current thread's fixed-file table, the file the caller
/// means until then.
#[derive(Clone, Copy, Debug)]
pub enum BackendFd {
    /// A plain (non-registered) file descriptor.
    Raw(RawFd),
    /// An index into the ring's registered fixed-file table.
    Fixed(u16),
}

fn buf_len(buf: &[u8]) -> io::Result<u32> {
    u32::try_from(buf.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "buffer too large"))
}

/// Future of an op that owns one buffer; resolves to the syscall result
/// plus the buffer handed back.
#[derive(Debug)]
pub struct BufOp {
    op: Op,
}

impl Future for BufOp {
    type Output = (io::Result<u32>, Box<[u8]>);

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let (result, resources) = ready!(self.op.poll_single(cx));
        Poll::Ready((result.io(), resources.into_buffer()))
    }
}

/// Future of an op without resources; resolves to the syscall result.
#[derive(Debug)]
pub struct RawOp {
    op: Op,
}

impl Future for RawOp {
    type Output = io::Result<u32>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let (result, _) = ready!(self.op.poll_single(cx));
        Poll::Ready(result.io())
    }
}

macro_rules! start {
    ($($future:ident: $handle:ident, $resources:ident;)*) => {$(
        impl Start for $future {
            #[inline(always)] // as `Op::submit_classed`
            unsafe fn start(
                fd: Option<&SharedFd>,
                request: &impl Lower,
                class: SqeClass,
            ) -> io::Result<$future> {
                let op = $handle::submit_classed(fd, request, Resources::$resources, class)?;
                Ok($future { op })
            }
        }
    )*};
}

start! {
    RawOp: Op, None;
    Accept: Op, Accept;
    AcceptMulti: MultiOp, Accept;
    PollMulti: MultiOp, None;
    Sleep: Op, None;
    SendZcOp: MultiOp, None;
}

/// Submit any [`Request`] and return its future.
///
/// It keeps nothing alive. Of the other functions of this module, those that
/// take an owned buffer (`Box<[u8]>`) keep that, and those that take a
/// [`SharedFd`] keep the fd. One that takes a [`BackendFd`] keeps nothing,
/// either.
///
/// # Errors
///
/// [`Unsupported`](io::ErrorKind::Unsupported) if the driver cannot do this
/// request. [`probe`](crate::uring::probe) says beforehand which kinds these
/// are; the compio driver also refuses a [`BackendFd::Fixed`], and a poll for
/// anything but `POLLIN` or `POLLOUT` alone. An operation that the kernel
/// lacks fails when its future is awaited. `submit` also fails
/// without a [`QueueRuntime`](crate::uring::QueueRuntime) on this thread. After
/// an error nothing is in flight.
///
/// # Safety
///
/// Until the operation's last completion, each pointer in `request` must be
/// valid as its field says, and each fd in it must be open (a
/// [`BackendFd`] must meet its contract). If the future is dropped earlier,
/// that is *later* than the drop: [`Reactor::drain`] tells when nothing is in
/// flight any more.
///
/// [`Reactor::drain`]: crate::uring::Reactor::drain
///
/// ```
/// use std::os::fd::AsRawFd;
/// use iotgt::uring::ops::{BackendFd, submit};
/// use iotgt::uring::{QueueRuntime, RingConfig, request};
///
/// let zero = std::fs::File::open("/dev/zero")?;
/// let mut buf = [1u8; 512];
/// let read = request::Read {
///     file: BackendFd::Raw(zero.as_raw_fd()),
///     ptr: buf.as_mut_ptr(),
///     len: 512,
///     offset: 0,
/// };
/// let rt = QueueRuntime::new(RingConfig::default())?;
/// // SAFETY: `zero` and `buf` outlive the read, which is awaited here.
/// let n = rt.block_on(async { unsafe { submit(&read) }?.await })?;
/// assert_eq!((n, buf), (512, [0; 512]));
/// # Ok::<(), std::io::Error>(())
/// ```
#[inline(always)] // as `Op::submit_classed`
pub unsafe fn submit<R: Request>(request: &R) -> io::Result<R::Op> {
    // SAFETY: the caller's contract is the same.
    unsafe { submit_on(None, request) }
}

/// As [`submit`], but the op's slab entry keeps a clone of `fd`.
///
/// # Safety
///
/// As [`submit`], except for `fd`.
#[inline(always)] // as `Op::submit_classed`
unsafe fn submit_on<R: Request>(fd: Option<&SharedFd>, request: &R) -> io::Result<R::Op> {
    // SAFETY: the caller's contract is the same.
    unsafe { R::Op::start(fd, request, R::CLASS) }
}

/// Read from `fd` at `offset` into an owned buffer.
///
/// For non-seekable fds (sockets via [`recv`], pipes, eventfds) pass
/// offset 0.
pub fn read_at(fd: &SharedFd, mut buf: Box<[u8]>, offset: u64) -> io::Result<BufOp> {
    let len = buf_len(&buf)?;
    let ptr = buf.as_mut_ptr();
    let op = Op::submit(
        Some(fd),
        &request::Read {
            file: BackendFd::Raw(fd.as_raw_fd()),
            ptr,
            len,
            offset,
        },
        Resources::Buffer(buf),
    )?;
    Ok(BufOp { op })
}

/// Write `buf` to `fd` at `offset`.
pub fn write_at(fd: &SharedFd, buf: Box<[u8]>, offset: u64) -> io::Result<BufOp> {
    let len = buf_len(&buf)?;
    let ptr = buf.as_ptr();
    let op = Op::submit(
        Some(fd),
        &request::Write {
            file: BackendFd::Raw(fd.as_raw_fd()),
            ptr,
            len,
            offset,
        },
        Resources::Buffer(buf),
    )?;
    Ok(BufOp { op })
}

/// Receive from a socket into an owned buffer.
pub fn recv(fd: &SharedFd, mut buf: Box<[u8]>) -> io::Result<BufOp> {
    let len = buf_len(&buf)?;
    let ptr = buf.as_mut_ptr();
    let op = Op::submit_classed(
        Some(fd),
        &request::Recv {
            fd: fd.as_raw_fd(),
            ptr,
            len,
        },
        Resources::Buffer(buf),
        SqeClass::Recv,
    )?;
    Ok(BufOp { op })
}

/// Send an owned buffer on a socket.
pub fn send(fd: &SharedFd, buf: Box<[u8]>) -> io::Result<BufOp> {
    let len = buf_len(&buf)?;
    let ptr = buf.as_ptr();
    let op = Op::submit_classed(
        Some(fd),
        &request::Send {
            fd: fd.as_raw_fd(),
            ptr,
            len,
        },
        Resources::Buffer(buf),
        SqeClass::Send,
    )?;
    Ok(BufOp { op })
}

/// Future of a two-segment vectored send; hands both buffers back.
#[derive(Debug)]
pub struct SendVectored {
    op: Op,
}

impl Future for SendVectored {
    type Output = (io::Result<u32>, [Box<[u8]>; 2]);

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let (result, resources) = ready!(self.op.poll_single(cx));
        Poll::Ready((result.io(), resources.into_msg().bufs))
    }
}

/// Vectored send of `header` then `payload` in a single SENDMSG — the
/// phase-1 "PDU header + data in one op" primitive.
pub fn send_vectored(
    fd: &SharedFd,
    header: Box<[u8]>,
    payload: Box<[u8]>,
) -> io::Result<SendVectored> {
    let msg = MsgResources::new_send(header, payload);
    let op = Op::submit_classed(
        Some(fd),
        &request::SendMsg {
            fd: fd.as_raw_fd(),
            msg: &msg.msghdr,
        },
        Resources::Msg(msg),
        SqeClass::Send,
    )?;
    Ok(SendVectored { op })
}

/// Future resolving to one accepted connection.
#[derive(Debug)]
pub struct Accept {
    op: Op,
}

impl Future for Accept {
    type Output = io::Result<OwnedFd>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let (result, _) = ready!(self.op.poll_single(cx));
        // SAFETY: a successful accept CQE carries a fresh fd owned by us.
        Poll::Ready(
            result
                .io()
                .map(|fd| unsafe { OwnedFd::from_raw_fd(fd as RawFd) }),
        )
    }
}

/// Accept one connection on a listening socket. If the future is dropped, a
/// connection that the kernel accepted for it is closed.
pub fn accept(fd: &SharedFd) -> io::Result<Accept> {
    // SAFETY: it names no memory, and the op's slab entry keeps the fd open.
    unsafe { submit_on(Some(fd), &request::Accept { fd: fd.as_raw_fd() }) }
}

/// Stream of accepted connections from a multishot accept.
#[derive(Debug)]
pub struct AcceptMulti {
    op: MultiOp,
}

impl AcceptMulti {
    /// Next accepted connection; `None` once the multishot terminates
    /// (listener closed or cancelled).
    pub async fn next(&mut self) -> Option<io::Result<OwnedFd>> {
        let result = std::future::poll_fn(|cx| self.op.poll_next(cx)).await?;
        // SAFETY: as for `Accept`, the CQE result is a fresh owned fd.
        Some(
            result
                .io()
                .map(|fd| unsafe { OwnedFd::from_raw_fd(fd as RawFd) }),
        )
    }
}

/// Multishot accept: one SQE, a CQE per incoming connection. Dropping the
/// stream closes the accepted connections that nobody took from it.
pub fn accept_multi(fd: &SharedFd) -> io::Result<AcceptMulti> {
    // SAFETY: it names no memory, and the op's slab entry keeps the fd open.
    unsafe { submit_on(Some(fd), &request::AcceptMulti { fd: fd.as_raw_fd() }) }
}

/// Future of a ring timer.
#[derive(Debug)]
pub struct Sleep {
    op: Op,
}

impl Future for Sleep {
    type Output = io::Result<()>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let (result, _) = ready!(self.op.poll_single(cx));
        Poll::Ready(match result.io() {
            // ETIME is the normal "timer fired" completion.
            Err(err) if err.raw_os_error() != Some(libc::ETIME) => Err(err),
            _ => Ok(()),
        })
    }
}

/// Wait for `fd` to become ready for the given `poll(2)` event mask (e.g.
/// `libc::POLLIN`) via `IORING_OP_POLL_ADD` (one-shot). On readiness the op
/// completes with the returned events mask; re-issue to wait again. Lets a
/// queue thread's reactor wake on an arbitrary external fd — e.g. an RDMA
/// completion-channel fd — through the same `submit_and_wait` park as its IO,
/// instead of busy-polling that fd.
pub fn poll_add(fd: &SharedFd, events: u32) -> io::Result<RawOp> {
    // SAFETY: it names no memory, and the op's slab entry keeps the fd open.
    unsafe {
        submit_on(
            Some(fd),
            &request::Poll {
                fd: fd.as_raw_fd(),
                events,
            },
        )
    }
}

/// Stream of readiness events from a multishot `IORING_OP_POLL_ADD`: one SQE,
/// a CQE per readiness edge. The persistent analog of [`poll_add`] — the op is
/// registered once and stays armed, so a reactor loop watching an RDMA
/// completion-channel fd never re-registers per wake (no drop/re-submit churn).
#[derive(Debug)]
pub struct PollMulti {
    op: MultiOp,
}

impl PollMulti {
    /// Next readiness (`poll(2)` revents mask); `None` once the multishot
    /// terminates (fd closed / cancelled / the kernel cleared `F_MORE`).
    pub async fn next(&mut self) -> Option<io::Result<u32>> {
        let result = std::future::poll_fn(|cx| self.op.poll_next(cx)).await?;
        Some(result.io())
    }
}

/// Multishot poll: one SQE, a CQE each time `fd` is ready for `events` (e.g.
/// `libc::POLLIN`). See [`poll_add`] for the one-shot form.
pub fn poll_add_multi(fd: &SharedFd, events: u32) -> io::Result<PollMulti> {
    // SAFETY: it names no memory, and the op's slab entry keeps the fd open.
    unsafe {
        submit_on(
            Some(fd),
            &request::PollMulti {
                fd: fd.as_raw_fd(),
                events,
            },
        )
    }
}

/// Sleep via `IORING_OP_TIMEOUT` — the only timer primitive on queue
/// threads (Tokio's time driver is disabled there).
pub fn sleep(duration: Duration) -> io::Result<Sleep> {
    let timespec = Box::new(Timespec {
        sec: duration.as_secs() as i64,
        nsec: duration.subsec_nanos().into(),
    });
    let op = Op::submit(
        None,
        &request::Timeout {
            timespec: &*timespec,
        },
        Resources::Timespec(timespec),
    )?;
    Ok(Sleep { op })
}

/// `fsync(2)` / `fdatasync(2)` via the ring.
///
/// # Safety
///
/// `file` must meet [`BackendFd`]'s contract.
pub unsafe fn fsync(file: BackendFd, datasync: bool) -> io::Result<RawOp> {
    // SAFETY: the caller's contract is that of `submit`.
    unsafe { submit(&request::Fsync { file, datasync }) }
}

/// `fallocate(2)` via the ring (`FALLOC_FL_*` modes: punch-hole,
/// zero-range, ... — the file backend's discard/write-zeroes primitive).
///
/// # Safety
///
/// `file` must meet [`BackendFd`]'s contract.
pub unsafe fn fallocate(file: BackendFd, mode: i32, offset: u64, len: u64) -> io::Result<RawOp> {
    // SAFETY: the caller's contract is that of `submit`.
    unsafe {
        submit(&request::Fallocate {
            file,
            mode,
            offset,
            len,
        })
    }
}

/// Discard `len` bytes of a block device at byte `offset` through the
/// ring (`BLOCK_URING_CMD_DISCARD`) — the bdev counterpart of
/// [`fallocate`] punch-hole. The kernel reads the range from `addr`
/// (start) and `addr3` (length, the first 8 bytes of the 16-byte command
/// payload); both must be logical-block aligned. `EOPNOTSUPP` means the
/// store cannot unmap: a device without discard (`blkdev_cmd_discard`), or
/// an fd whose `f_op` has no `uring_cmd` at all (pre-6.12 block devices,
/// regular files — `io_uring_cmd_prep`). `EINVAL` is a misaligned, empty or
/// past-the-end range (`blk_validate_byte_range`), never "unsupported";
/// `EBUSY` is the bdev page cache refusing to invalidate under a racing
/// write. None of them touch the data.
///
/// # Safety
///
/// `file` must meet [`BackendFd`]'s contract.
pub unsafe fn block_discard(file: BackendFd, offset: u64, len: u64) -> io::Result<RawOp> {
    // SAFETY: the caller's contract is that of `submit`.
    unsafe { submit(&request::BlockDiscard { file, offset, len }) }
}

/// Receive into caller-managed memory (queue-slot buffers).
///
/// # Safety
///
/// `ptr..ptr+len` must remain valid and unaliased for writes until this
/// op's terminal CQE has been reaped — which, if the returned future is
/// dropped before completion, is *later* than the drop: the caller must
/// keep the memory alive until [`crate::uring::Reactor::drain`] (or queue
/// teardown) confirms no ops are pending.
pub unsafe fn recv_raw(fd: &SharedFd, ptr: *mut u8, len: u32) -> io::Result<RawOp> {
    // SAFETY: the caller sees to the memory, and the op's slab entry to the fd.
    unsafe {
        submit_on(
            Some(fd),
            &request::Recv {
                fd: fd.as_raw_fd(),
                ptr,
                len,
            },
        )
    }
}

/// Vectored receive into caller-managed iovecs described by a `msghdr`,
/// requesting `MSG_WAITALL`: the kernel scatters the arriving bytes across
/// the iovecs and holds the op until they are full (best-effort — may
/// still return short on EOF/error; callers handle the short return).
///
/// # Safety
///
/// `msg`, its iovec array, and every buffer the iovecs reference must
/// remain valid and unaliased for writes until this op's terminal CQE has
/// been reaped — same contract as [`recv_raw`].
pub unsafe fn recvmsg_raw(fd: &SharedFd, msg: *mut libc::msghdr) -> io::Result<RawOp> {
    // SAFETY: the caller sees to the memory, and the op's slab entry to the fd.
    unsafe {
        submit_on(
            Some(fd),
            &request::RecvMsg {
                fd: fd.as_raw_fd(),
                msg,
            },
        )
    }
}

/// Stream of received chunks from a multishot recv backed by a
/// provided-buffer ring ([`crate::uring::bufring::BufRing`]).
#[derive(Debug)]
pub struct RecvMultiOp {
    op: MultiOp,
}

impl RecvMultiOp {
    /// Next received chunk. `None` on orderly EOF (peer closed) or once the
    /// multishot has fully ended; `Some(Err(ENOBUFS))` when the buffer
    /// group ran dry — in both terminal cases the caller replenishes
    /// buffers and re-arms with a fresh [`recv_multi`].
    pub async fn next(&mut self) -> Option<io::Result<crate::uring::bufring::RecvChunk>> {
        let result = std::future::poll_fn(|cx| self.op.poll_next(cx)).await?;
        let more = result.more();
        match result.io() {
            Ok(0) => None, // EOF
            Ok(len) => match result.ring_buffer() {
                Some((bid, buf_more)) => Some(Ok(crate::uring::bufring::RecvChunk {
                    bid,
                    len,
                    more,
                    buf_more,
                })),
                None => Some(Err(io::Error::other("recv CQE carried no buffer"))),
            },
            Err(e) => Some(Err(e)),
        }
    }
}

/// Multishot recv drawing buffers from the `bgid` provided-buffer ring.
/// One SQE; a CQE per received chunk until the group drains or EOF.
///
/// A ring has one consumer: do not call this for the ring of a reader, such as
/// the `StreamReader` of the crate `iotgt`. The reader would not count the
/// chunks taken here, and return wrong bytes.
pub fn recv_multi(fd: &SharedFd, bgid: u16) -> io::Result<RecvMultiOp> {
    let op = MultiOp::submit_classed(
        Some(fd),
        &request::RecvMulti {
            fd: fd.as_raw_fd(),
            bgid,
        },
        Resources::None,
        SqeClass::Recv,
    )?;
    Ok(RecvMultiOp { op })
}

/// Vectored send described by a caller-managed `msghdr` — the batched
/// gather-send primitive (header arena + slot-payload iovecs).
///
/// # Safety
///
/// `msg`, its iovec array, and every buffer the iovecs reference must
/// remain valid (reads only) until this op's terminal CQE has been
/// reaped — same contract as [`recv_raw`].
pub unsafe fn sendmsg_raw(fd: &SharedFd, msg: *const libc::msghdr) -> io::Result<RawOp> {
    // SAFETY: the caller sees to the memory, and the op's slab entry to the fd.
    unsafe {
        submit_on(
            Some(fd),
            &request::SendMsg {
                fd: fd.as_raw_fd(),
                msg,
            },
        )
    }
}

/// Handle to an in-flight zero-copy vectored send.
///
/// ZC sends complete in two CQEs: the send result first (awaited via
/// [`SendZcOp::sent`]), then a notification once the kernel drops its
/// last page reference ([`SendZcOp::into_notif`]). The notif handle
/// must be taken and awaited (or deliberately orphaned) before any
/// referenced memory is reused.
#[derive(Debug)]
pub struct SendZcOp {
    op: MultiOp,
}

impl SendZcOp {
    /// Await the send CQE: bytes accepted into the socket, as
    /// `sendmsg(2)`. Call exactly once, before [`Self::into_notif`].
    pub async fn sent(&mut self) -> io::Result<u32> {
        let result = std::future::poll_fn(|cx| self.op.poll_next(cx))
            .await
            .expect("ZC send: result CQE precedes termination");
        result.io()
    }

    /// The notification future gating buffer reuse. Take it even on
    /// the error path: a failed ZC send may still have pinned pages
    /// (`F_MORE` on the result CQE) and post a notif; if it did not,
    /// the future resolves immediately.
    pub fn into_notif(self) -> ZcNotif {
        ZcNotif { op: self.op }
    }
}

/// Future of a ZC send's notification CQE; yields `true` when the
/// kernel reported the data was copied rather than sent zero-copy
/// (REPORT_USAGE — always the case on loopback).
#[derive(Debug)]
pub struct ZcNotif {
    op: MultiOp,
}

impl Future for ZcNotif {
    type Output = bool;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut copied = false;
        // The notif is the terminal CQE: one Some (the notif itself,
        // or nothing at all if the errored send never pinned pages),
        // then None.
        while let Some(result) = ready!(self.op.poll_next(cx)) {
            copied = result.zc_copied();
        }
        Poll::Ready(copied)
    }
}

/// Zero-copy vectored send described by a caller-managed `msghdr`
/// (`IORING_OP_SENDMSG_ZC`); completes in two CQEs — see [`SendZcOp`].
/// REPORT_USAGE is always requested.
///
/// # Safety
///
/// `msg`, its iovec array, and every buffer the iovecs reference must
/// remain valid (reads only) until this op's **terminal** CQE — the
/// notification, not the send result. The kernel snapshots the iovec
/// array at issue, so its *contents* may be rewritten once the send
/// result has been reaped (short-send resume), but all memory must
/// stay allocated until the notification is reaped,
/// [`crate::uring::Reactor::drain`] returns, or queue teardown completes.
pub unsafe fn sendmsg_zc_raw(fd: &SharedFd, msg: *const libc::msghdr) -> io::Result<SendZcOp> {
    // SAFETY: the caller sees to the memory, and the op's slab entry to the fd.
    unsafe {
        submit_on(
            Some(fd),
            &request::SendMsgZc {
                fd: fd.as_raw_fd(),
                msg,
            },
        )
    }
}

/// Vectored zero-copy send (`SEND_ZC` + `VECTORIZED` + `FIXED_BUF`) whose
/// every `iov` segment lies inside the single registered buffer `buf_index`.
/// The kernel reuses that buffer's registration — no per-send page-pin or
/// IOMMU map, unlike [`sendmsg_zc_raw`]. Two CQEs (send result, then notif),
/// same as [`SendZcOp`]; REPORT_USAGE is requested. Requires kernel
/// `IORING_SEND_VECTORIZED` support; a kernel without it fails the send with
/// `EOPNOTSUPP`, which the caller detects and falls back from.
///
/// # Safety
///
/// `iov` (an array of `nr_segs` entries) and the registered buffer must stay
/// valid (reads only) until this op's **terminal** (notification) CQE — same
/// contract as [`sendmsg_zc_raw`]. Every segment must fall within the bytes
/// registered under `buf_index`, or the kernel rejects the import (`EFAULT`).
pub unsafe fn send_zc_vec_fixed_raw(
    fd: &SharedFd,
    iov: *const libc::iovec,
    nr_segs: u32,
    buf_index: u16,
) -> io::Result<SendZcOp> {
    // SAFETY: the caller sees to the memory, and the op's slab entry to the fd.
    unsafe {
        submit_on(
            Some(fd),
            &request::SendZcVecFixed {
                fd: fd.as_raw_fd(),
                iov,
                nr_segs,
                buf_index,
            },
        )
    }
}

/// Positional read into caller-managed memory.
///
/// # Safety
///
/// Same contract as [`recv_raw`], and `file` must meet [`BackendFd`]'s.
pub unsafe fn read_at_raw(
    file: BackendFd,
    ptr: *mut u8,
    len: u32,
    offset: u64,
) -> io::Result<RawOp> {
    // SAFETY: the caller's contract is that of `submit`.
    unsafe {
        submit(&request::Read {
            file,
            ptr,
            len,
            offset,
        })
    }
}

/// Positional write from caller-managed memory.
///
/// # Safety
///
/// Same contract as [`recv_raw`] (reads only), and `file` must meet
/// [`BackendFd`]'s.
pub unsafe fn write_at_raw(
    file: BackendFd,
    ptr: *const u8,
    len: u32,
    offset: u64,
) -> io::Result<RawOp> {
    // SAFETY: the caller's contract is that of `submit`.
    unsafe {
        submit(&request::Write {
            file,
            ptr,
            len,
            offset,
        })
    }
}

/// Positional vectored read into caller-managed iovecs. `rw_flags` is a
/// `preadv2(2)` flag bitset (e.g. `RWF_DONTCACHE`).
///
/// # Safety
///
/// Same contract as [`recv_raw`]: the `iovec` array *and* every buffer it
/// points at must stay valid and exclusively borrowed until the terminal
/// CQE is reaped. `file` must meet [`BackendFd`]'s contract.
pub unsafe fn readv_at_raw(
    file: BackendFd,
    iov: *const libc::iovec,
    n: u32,
    offset: u64,
    rw_flags: i32,
) -> io::Result<RawOp> {
    // SAFETY: the caller's contract is that of `submit`.
    unsafe {
        submit(&request::Readv {
            file,
            iov,
            n,
            offset,
            rw_flags,
            fixed_buf: None,
        })
    }
}

/// Positional vectored write from caller-managed iovecs. `rw_flags` is a
/// `pwritev2(2)` flag bitset (e.g. `RWF_DONTCACHE`).
///
/// # Safety
///
/// Same contract as [`readv_at_raw`] (reads the buffers only).
pub unsafe fn writev_at_raw(
    file: BackendFd,
    iov: *const libc::iovec,
    n: u32,
    offset: u64,
    rw_flags: i32,
) -> io::Result<RawOp> {
    // SAFETY: the caller's contract is that of `submit`.
    unsafe {
        submit(&request::Writev {
            file,
            iov,
            n,
            offset,
            rw_flags,
            fixed_buf: None,
        })
    }
}

/// Vectored read (`READV_FIXED`) whose iovecs point into the registered
/// buffer `buf_index` — the kernel uses the pre-pinned mapping instead of
/// mapping the pages per IO. `rw_flags` is a `preadv2(2)` flag bitset.
///
/// # Safety
///
/// Same contract as [`readv_at_raw`], and every `iov_base` must fall within
/// the region registered at `buf_index` (the connection's pool arena).
pub unsafe fn readv_fixed_at_raw(
    file: BackendFd,
    iov: *const libc::iovec,
    n: u32,
    offset: u64,
    buf_index: u16,
    rw_flags: i32,
) -> io::Result<RawOp> {
    // SAFETY: the caller's contract is that of `submit`.
    unsafe {
        submit(&request::Readv {
            file,
            iov,
            n,
            offset,
            rw_flags,
            fixed_buf: Some(buf_index),
        })
    }
}

/// Vectored write (`WRITEV_FIXED`) from the registered buffer `buf_index`.
///
/// # Safety
///
/// Same contract as [`readv_fixed_at_raw`] (reads the buffers only).
pub unsafe fn writev_fixed_at_raw(
    file: BackendFd,
    iov: *const libc::iovec,
    n: u32,
    offset: u64,
    buf_index: u16,
    rw_flags: i32,
) -> io::Result<RawOp> {
    // SAFETY: the caller's contract is that of `submit`.
    unsafe {
        submit(&request::Writev {
            file,
            iov,
            n,
            offset,
            rw_flags,
            fixed_buf: Some(buf_index),
        })
    }
}
