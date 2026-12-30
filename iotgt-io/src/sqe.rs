//! The one place that turns a [`request`] into an io_uring SQE.

use io_uring::{opcode, squeue, types};

use crate::ops::BackendFd;
use crate::request::{self, Timespec};

/// `BLOCK_URING_CMD_DISCARD` (`_IO(0x12, 0)`): the block layer's
/// `IORING_OP_URING_CMD` discard, Linux ≥ 6.12 (`blkdev_uring_cmd`).
const BLOCK_URING_CMD_DISCARD: u32 = 0x12 << 8;

/// `IORING_SEND_ZC_REPORT_USAGE`: ask the notification CQE to report
/// whether the kernel copied (the loopback fallback). Rides the SQE
/// ioprio field; the io-uring crate does not re-export the constant.
const SEND_ZC_REPORT_USAGE: u16 = 8;
/// `IORING_SEND_VECTORIZED` (kernel ABI bit 5): make `SEND_ZC` read `addr`
/// as an iovec array of `len` segments instead of one buffer. With
/// `FIXED_BUF` set, every segment must lie inside the registered buffer
/// `buf_index` — a vectored zero-copy send that reuses one registration
/// (no per-send page-pin/IOMMU map). Rides the SQE ioprio; not in the crate.
const SEND_VECTORIZED: u16 = 1 << 5;

// `Timeout` hands the kernel our `Timespec` in place of the crate's.
const _: () = assert!(
    size_of::<Timespec>() == size_of::<types::Timespec>()
        && align_of::<Timespec>() == align_of::<types::Timespec>()
);

/// How io_uring does a request.
pub(crate) trait ToSqe {
    /// The SQE of this request; the reactor sets its `user_data`.
    fn sqe(&self) -> squeue::Entry;
}

/// The SQE that `build` makes, on `file`. The crate's own `types::Fixed` sets
/// the same number and flag, but is another type than `types::Fd`, so each op
/// would have to be built twice.
fn on_file(file: BackendFd, build: impl FnOnce(types::Fd) -> squeue::Entry) -> squeue::Entry {
    match file {
        BackendFd::Raw(fd) => build(types::Fd(fd)),
        BackendFd::Fixed(idx) => build(types::Fd(idx.into())).flags(squeue::Flags::FIXED_FILE),
    }
}

impl ToSqe for request::Read {
    fn sqe(&self) -> squeue::Entry {
        on_file(self.file, |fd| {
            opcode::Read::new(fd, self.ptr, self.len)
                .offset(self.offset)
                .build()
        })
    }
}

impl ToSqe for request::Write {
    fn sqe(&self) -> squeue::Entry {
        on_file(self.file, |fd| {
            opcode::Write::new(fd, self.ptr, self.len)
                .offset(self.offset)
                .build()
        })
    }
}

impl ToSqe for request::Readv {
    fn sqe(&self) -> squeue::Entry {
        on_file(self.file, |fd| match self.fixed_buf {
            None => opcode::Readv::new(fd, self.iov, self.n)
                .offset(self.offset)
                .rw_flags(self.rw_flags)
                .build(),
            Some(buf_index) => opcode::ReadvFixed::new(fd, self.iov, self.n, buf_index)
                .offset(self.offset)
                .rw_flags(self.rw_flags)
                .build(),
        })
    }
}

impl ToSqe for request::Writev {
    fn sqe(&self) -> squeue::Entry {
        on_file(self.file, |fd| match self.fixed_buf {
            None => opcode::Writev::new(fd, self.iov, self.n)
                .offset(self.offset)
                .rw_flags(self.rw_flags)
                .build(),
            Some(buf_index) => opcode::WritevFixed::new(fd, self.iov, self.n, buf_index)
                .offset(self.offset)
                .rw_flags(self.rw_flags)
                .build(),
        })
    }
}

impl ToSqe for request::Fsync {
    fn sqe(&self) -> squeue::Entry {
        let flags = if self.datasync {
            types::FsyncFlags::DATASYNC
        } else {
            types::FsyncFlags::empty()
        };
        on_file(self.file, |fd| opcode::Fsync::new(fd).flags(flags).build())
    }
}

impl ToSqe for request::Fallocate {
    fn sqe(&self) -> squeue::Entry {
        on_file(self.file, |fd| {
            opcode::Fallocate::new(fd, self.len)
                .offset(self.offset)
                .mode(self.mode)
                .build()
        })
    }
}

impl ToSqe for request::BlockDiscard {
    fn sqe(&self) -> squeue::Entry {
        // The range is `addr` (start) and `addr3` (length), the first 8
        // bytes of the 16-byte command payload.
        let mut cmd = [0u8; 16];
        cmd[..8].copy_from_slice(&self.len.to_ne_bytes());
        on_file(self.file, |fd| {
            opcode::UringCmd16::new(fd, BLOCK_URING_CMD_DISCARD)
                .cmd(cmd)
                .addr(Some(self.offset))
                .build()
        })
    }
}

impl ToSqe for request::Recv {
    fn sqe(&self) -> squeue::Entry {
        opcode::Recv::new(types::Fd(self.fd), self.ptr, self.len).build()
    }
}

impl ToSqe for request::RecvMsg {
    fn sqe(&self) -> squeue::Entry {
        opcode::RecvMsg::new(types::Fd(self.fd), self.msg)
            .flags(libc::MSG_WAITALL as u32)
            .build()
    }
}

#[cfg(feature = "unstable")]
impl ToSqe for request::RecvMulti {
    fn sqe(&self) -> squeue::Entry {
        opcode::RecvMulti::new(types::Fd(self.fd), self.bgid).build()
    }
}

impl ToSqe for request::Send {
    fn sqe(&self) -> squeue::Entry {
        opcode::Send::new(types::Fd(self.fd), self.ptr, self.len).build()
    }
}

impl ToSqe for request::SendMsg {
    fn sqe(&self) -> squeue::Entry {
        opcode::SendMsg::new(types::Fd(self.fd), self.msg).build()
    }
}

impl ToSqe for request::SendMsgZc {
    fn sqe(&self) -> squeue::Entry {
        opcode::SendMsgZc::new(types::Fd(self.fd), self.msg)
            .ioprio(SEND_ZC_REPORT_USAGE)
            .build()
    }
}

impl ToSqe for request::SendZcVecFixed {
    fn sqe(&self) -> squeue::Entry {
        opcode::SendZc::new(types::Fd(self.fd), self.iov.cast(), self.nr_segs)
            .buf_index(Some(self.buf_index))
            .zc_flags(SEND_ZC_REPORT_USAGE | SEND_VECTORIZED)
            .build()
    }
}

impl ToSqe for request::Accept {
    fn sqe(&self) -> squeue::Entry {
        let null = std::ptr::null_mut();
        opcode::Accept::new(types::Fd(self.fd), null, null.cast())
            .flags(libc::SOCK_CLOEXEC)
            .build()
    }
}

impl ToSqe for request::AcceptMulti {
    fn sqe(&self) -> squeue::Entry {
        opcode::AcceptMulti::new(types::Fd(self.fd))
            .flags(libc::SOCK_CLOEXEC)
            .build()
    }
}

impl ToSqe for request::Poll {
    fn sqe(&self) -> squeue::Entry {
        opcode::PollAdd::new(types::Fd(self.fd), self.events).build()
    }
}

impl ToSqe for request::PollMulti {
    fn sqe(&self) -> squeue::Entry {
        opcode::PollAdd::new(types::Fd(self.fd), self.events)
            .multi(true)
            .build()
    }
}

impl ToSqe for request::Timeout {
    fn sqe(&self) -> squeue::Entry {
        opcode::Timeout::new(self.timespec.cast()).build()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(sqe: squeue::Entry) -> [u8; 64] {
        // SAFETY: an `Entry` is the kernel's 64-byte `io_uring_sqe`, which the
        // crate zeroes before it fills in the fields of the op.
        unsafe { std::mem::transmute(sqe) }
    }

    #[test]
    fn fixed_file_matches_the_crate() {
        let ptr = std::ptr::dangling_mut::<u8>();
        let read = |file| {
            let request = request::Read {
                file,
                ptr,
                len: 512,
                offset: 4096,
            };
            bytes(request.sqe())
        };
        assert_eq!(
            read(BackendFd::Fixed(7)),
            bytes(
                opcode::Read::new(types::Fixed(7), ptr, 512)
                    .offset(4096)
                    .build()
            )
        );
        assert_eq!(
            read(BackendFd::Raw(7)),
            bytes(
                opcode::Read::new(types::Fd(7), ptr, 512)
                    .offset(4096)
                    .build()
            )
        );
    }
}
