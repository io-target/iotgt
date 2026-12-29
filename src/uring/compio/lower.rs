//! The one place that turns a [`request`] into a compio op.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

use compio_driver::OpCode;
use compio_driver::op::{self, Interest, RecvFlags, SendFlags};

use crate::uring::compio::ops::{Blocking, Fd, Source, Target, Wait, check};
use crate::uring::compio::reactor::Entry;
use crate::uring::ops::{BackendFd, SharedFd};
use crate::uring::request;

/// How compio does a request.
pub trait ToCompio {
    /// The op that does this request. An error means that nothing was
    /// submitted; `Unsupported`, that this driver cannot do it.
    ///
    /// `entry` is the slab entry that the op will have.
    fn op(&self, entry: &mut Entry<'_>) -> io::Result<impl OpCode + 'static>;
}

/// Name `file` for an op on the thread pool. The job may run after the caller
/// has closed the file, and another one could have its number by then, so the
/// entry holds a duplicate, unless it already holds the file.
fn on_file(file: BackendFd, entry: &mut Entry<'_>) -> io::Result<RawFd> {
    let BackendFd::Raw(fd) = file else {
        return Err(io::ErrorKind::Unsupported.into()); // no registered files
    };
    if let Some(held) = &entry.fd {
        return Ok(held.as_raw_fd());
    }
    // SAFETY: takes no pointers; a bad fd is an error.
    let dup = check(unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) })?;
    Ok(entry.hold(dup))
}

impl Entry<'_> {
    /// Keep `fd`, which a system call just made, open until the entry is freed.
    fn hold(&mut self, fd: usize) -> RawFd {
        let fd = RawFd::try_from(fd).expect("fds are ints");
        // SAFETY: a fresh fd that nobody else owns.
        *self.fd = Some(SharedFd::new(unsafe { OwnedFd::from_raw_fd(fd) }));
        fd
    }
}

/// The events of `fd` in `events` that are there now, as `poll(2)`.
fn ready(fd: RawFd, events: i16) -> io::Result<usize> {
    let mut poll = libc::pollfd {
        fd,
        events,
        revents: 0,
    };
    // SAFETY: `poll` is one valid `pollfd`.
    match check(unsafe { libc::poll(&raw mut poll, 1, 0) })? {
        0 => Err(io::ErrorKind::WouldBlock.into()),
        _ => Ok(poll.revents.cast_unsigned().into()),
    }
}

impl ToCompio for request::Read {
    fn op(&self, entry: &mut Entry<'_>) -> io::Result<impl OpCode + 'static> {
        let fd = Fd(on_file(self.file, entry)?);
        let (ptr, len) = (self.ptr, self.len);
        Ok(op::ReadAt::new(fd, self.offset, Target { ptr, len }))
    }
}

impl ToCompio for request::Write {
    fn op(&self, entry: &mut Entry<'_>) -> io::Result<impl OpCode + 'static> {
        let fd = Fd(on_file(self.file, entry)?);
        let (ptr, len) = (self.ptr, self.len);
        Ok(op::WriteAt::new(fd, self.offset, Source { ptr, len }))
    }
}

impl ToCompio for request::Readv {
    fn op(&self, entry: &mut Entry<'_>) -> io::Result<impl OpCode + 'static> {
        let fd = on_file(self.file, entry)?;
        let request::Readv { iov, n, .. } = *self;
        let (n, offset, flags) = (n.cast_signed(), self.offset.cast_signed(), self.rw_flags);
        // SAFETY: the request's pointers are valid until the op completes.
        let call = move || check(unsafe { libc::preadv2(fd, iov, n, offset, flags) });
        Ok(Blocking(call))
    }
}

impl ToCompio for request::Writev {
    fn op(&self, entry: &mut Entry<'_>) -> io::Result<impl OpCode + 'static> {
        let fd = on_file(self.file, entry)?;
        let request::Writev { iov, n, .. } = *self;
        let (n, offset, flags) = (n.cast_signed(), self.offset.cast_signed(), self.rw_flags);
        // SAFETY: the request's pointers are valid until the op completes.
        let call = move || check(unsafe { libc::pwritev2(fd, iov, n, offset, flags) });
        Ok(Blocking(call))
    }
}

impl ToCompio for request::Fsync {
    fn op(&self, entry: &mut Entry<'_>) -> io::Result<impl OpCode + 'static> {
        let fd = Fd(on_file(self.file, entry)?);
        Ok(op::Sync::new(fd, self.datasync))
    }
}

impl ToCompio for request::Fallocate {
    fn op(&self, entry: &mut Entry<'_>) -> io::Result<impl OpCode + 'static> {
        let fd = on_file(self.file, entry)?;
        let (mode, offset, len) = (self.mode, self.offset, self.len);
        let (offset, len) = (offset.cast_signed(), len.cast_signed());
        // SAFETY: takes no pointers.
        let call = move || check(unsafe { libc::fallocate(fd, mode, offset, len) });
        Ok(Blocking(call))
    }
}

/// `BLKDISCARD` (`_IO(0x12, 119)`), which `libc` does not have.
const BLKDISCARD: libc::Ioctl = 0x1277;

impl ToCompio for request::BlockDiscard {
    fn op(&self, entry: &mut Entry<'_>) -> io::Result<impl OpCode + 'static> {
        let fd = on_file(self.file, entry)?;
        let range = [self.offset, self.len];
        Ok(Blocking(move || {
            // SAFETY: the ioctl reads two `u64` from `range`.
            let res = check(unsafe { libc::ioctl(fd, BLKDISCARD, &raw const range) });
            // Not a block device: io_uring's discard says EOPNOTSUPP.
            res.map_err(|e| match e.raw_os_error() {
                Some(libc::ENOTTY) => io::Error::from_raw_os_error(libc::EOPNOTSUPP),
                _ => e,
            })
        }))
    }
}

// Our sockets may block, so each call on one says `MSG_DONTWAIT`.

impl ToCompio for request::Recv {
    fn op(&self, _: &mut Entry<'_>) -> io::Result<impl OpCode + 'static> {
        let (ptr, len) = (self.ptr, self.len);
        let flags = RecvFlags::DONTWAIT;
        Ok(op::Recv::new(Fd(self.fd), Target { ptr, len }, flags))
    }
}

impl ToCompio for request::RecvMsg {
    fn op(&self, _: &mut Entry<'_>) -> io::Result<impl OpCode + 'static> {
        let request::RecvMsg { fd, msg } = *self;
        Ok(Wait {
            fd,
            interest: Interest::Readable,
            // SAFETY: the request's pointer is valid until the op completes.
            call: move || check(unsafe { libc::recvmsg(fd, msg, libc::MSG_DONTWAIT) }),
            more: None,
        })
    }
}

impl ToCompio for request::Send {
    fn op(&self, _: &mut Entry<'_>) -> io::Result<impl OpCode + 'static> {
        let (ptr, len) = (self.ptr, self.len);
        let flags = SendFlags::DONTWAIT | SendFlags::NOSIGNAL;
        Ok(op::Send::new(Fd(self.fd), Source { ptr, len }, flags))
    }
}

impl ToCompio for request::SendMsg {
    fn op(&self, _: &mut Entry<'_>) -> io::Result<impl OpCode + 'static> {
        let request::SendMsg { fd, msg } = *self;
        let flags = libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL;
        Ok(Wait {
            fd,
            interest: Interest::Writable,
            // SAFETY: the request's pointer is valid until the op completes.
            call: move || check(unsafe { libc::sendmsg(fd, msg, flags) }),
            more: None,
        })
    }
}

/// Accept a connection if one waits. The listener may block, and `accept4` has
/// no flag against it.
fn accept(fd: RawFd) -> io::Result<usize> {
    ready(fd, libc::POLLIN)?;
    let null = std::ptr::null_mut();
    // SAFETY: the address pointers may be null.
    check(unsafe { libc::accept4(fd, null, null.cast(), 0) })
}

impl ToCompio for request::Accept {
    fn op(&self, _: &mut Entry<'_>) -> io::Result<impl OpCode + 'static> {
        let fd = self.fd;
        Ok(Wait {
            fd,
            interest: Interest::Readable,
            call: move || accept(fd),
            more: None,
        })
    }
}

impl ToCompio for request::AcceptMulti {
    fn op(&self, entry: &mut Entry<'_>) -> io::Result<impl OpCode + 'static> {
        let fd = self.fd;
        Ok(Wait {
            fd,
            interest: Interest::Readable,
            call: move || accept(fd),
            more: Some(entry.more()),
        })
    }
}

/// What compio has to wait for to see `events`, if it can.
fn interest(events: u32) -> io::Result<(i16, Interest)> {
    match i16::try_from(events) {
        Ok(libc::POLLIN) => Ok((libc::POLLIN, Interest::Readable)),
        Ok(libc::POLLOUT) => Ok((libc::POLLOUT, Interest::Writable)),
        _ => Err(io::ErrorKind::Unsupported.into()),
    }
}

impl ToCompio for request::Poll {
    fn op(&self, _: &mut Entry<'_>) -> io::Result<impl OpCode + 'static> {
        let fd = self.fd;
        let (events, interest) = interest(self.events)?;
        Ok(Wait {
            fd,
            interest,
            call: move || ready(fd, events),
            more: None,
        })
    }
}

impl ToCompio for request::PollMulti {
    /// As on io_uring, it completes once each time the fd becomes ready, not
    /// for as long as it is.
    fn op(&self, entry: &mut Entry<'_>) -> io::Result<impl OpCode + 'static> {
        interest(self.events)?;
        let edges = Edges::new(self.fd, self.events)?;
        Ok(Wait {
            fd: edges.0.as_raw_fd(),
            interest: Interest::Readable,
            call: move || edges.next(),
            more: Some(entry.more()),
        })
    }
}

/// An edge-triggered epoll on one fd. The op may own it: `next` never ends the
/// op, so compio stops waiting for the epoll before it drops the op.
struct Edges(OwnedFd);

impl Edges {
    fn new(fd: RawFd, events: u32) -> io::Result<Edges> {
        // SAFETY: takes no pointers.
        let epoll = check(unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) })?;
        // SAFETY: a fresh fd that nobody else owns.
        let epoll = unsafe { OwnedFd::from_raw_fd(RawFd::try_from(epoll).expect("fds are ints")) };
        // The bits of `EPOLLIN` and `EPOLLOUT` are those of `poll(2)`.
        let mut event = libc::epoll_event {
            events: events | libc::EPOLLET.cast_unsigned(),
            u64: 0,
        };
        let add = libc::EPOLL_CTL_ADD;
        // SAFETY: `event` is valid for the call.
        check(unsafe { libc::epoll_ctl(epoll.as_raw_fd(), add, fd, &raw mut event) })?;
        Ok(Edges(epoll))
    }

    /// The events of the next edge, or `WouldBlock`.
    fn next(&self) -> io::Result<usize> {
        let mut event = libc::epoll_event { events: 0, u64: 0 };
        // SAFETY: `event` has room for the one event asked for.
        match unsafe { libc::epoll_wait(self.0.as_raw_fd(), &raw mut event, 1, 0) } {
            1 => Ok(event.events as usize),
            _ => Err(io::ErrorKind::WouldBlock.into()),
        }
    }
}

impl ToCompio for request::Timeout {
    /// A `timerfd`, as a queue thread runs Tokio without its time driver. It
    /// completes with `ETIME`, as on io_uring.
    fn op(&self, entry: &mut Entry<'_>) -> io::Result<impl OpCode + 'static> {
        // SAFETY: the request's pointer is valid until the op completes.
        let request::Timespec { sec, nsec } = unsafe { *self.timespec };
        let zero = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let spec = libc::itimerspec {
            it_interval: zero,
            it_value: libc::timespec {
                tv_sec: sec,
                // All zero would never fire.
                tv_nsec: if sec == 0 { nsec.max(1) } else { nsec },
            },
        };
        let flags = libc::TFD_NONBLOCK | libc::TFD_CLOEXEC;
        // SAFETY: takes no pointers.
        let fd = check(unsafe { libc::timerfd_create(libc::CLOCK_MONOTONIC, flags) })?;
        // The entry has it and not the op: compio drops a finished op before it
        // takes the fd out of its epoll, which then has to be open.
        let fd = entry.hold(fd);
        // SAFETY: `spec` is valid for the call, and the old value may be null.
        check(unsafe { libc::timerfd_settime(fd, 0, &raw const spec, std::ptr::null_mut()) })?;
        Ok(Wait {
            fd,
            interest: Interest::Readable,
            call: move || {
                ready(fd, libc::POLLIN)?;
                Err(io::Error::from_raw_os_error(libc::ETIME))
            },
            more: None,
        })
    }
}

/// Any op type: there is never one.
type NoOp = Blocking<fn() -> io::Result<usize>>;

/// The answer to a request that this driver cannot do.
fn unsupported() -> io::Result<NoOp> {
    Err(io::ErrorKind::Unsupported.into())
}

impl ToCompio for request::RecvMulti {
    fn op(&self, _: &mut Entry<'_>) -> io::Result<impl OpCode + 'static> {
        unsupported()
    }
}

impl ToCompio for request::SendMsgZc {
    fn op(&self, _: &mut Entry<'_>) -> io::Result<impl OpCode + 'static> {
        unsupported()
    }
}

impl ToCompio for request::SendZcVecFixed {
    fn op(&self, _: &mut Entry<'_>) -> io::Result<impl OpCode + 'static> {
        unsupported()
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::os::unix::net::UnixStream;

    use crate::uring::{QueueRuntime, RingConfig, ops};

    /// `tests/uring_compio.rs` has the requests that are public.
    #[test]
    fn recv_multi_is_unsupported() {
        let rt = QueueRuntime::new(RingConfig::default()).unwrap();
        rt.block_on(async {
            let (a, _b) = UnixStream::pair().unwrap();
            let op = ops::recv_multi(&ops::SharedFd::new(a), 0);
            assert_eq!(op.unwrap_err().kind(), io::ErrorKind::Unsupported);
            assert_eq!(rt.reactor().pending_ops(), 0);
        });
    }
}
