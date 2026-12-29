use std::io;
use std::os::fd::RawFd;

/// How one operation ended, or one step of an op that completes more than
/// once. It has the methods of the io_uring driver's.
#[derive(Debug, Clone, Copy)]
pub(in crate::uring) struct Completion {
    /// ≥ 0 on success, `-errno` on failure.
    result: i32,
    more: bool,
}

impl Completion {
    pub(in crate::uring) fn new(result: &io::Result<usize>, more: bool) -> Completion {
        let result = match result {
            // Our ops transfer at most `i32::MAX` bytes, as every Linux call.
            Ok(n) => i32::try_from(*n).unwrap_or(i32::MAX),
            Err(e) => -e.raw_os_error().unwrap_or(libc::EIO),
        };
        Completion { result, more }
    }

    /// The count, or the OS error.
    pub(in crate::uring) fn io(self) -> io::Result<u32> {
        u32::try_from(self.result).map_err(|_| io::Error::from_raw_os_error(-self.result))
    }

    /// Whether more completions of this op follow.
    pub(in crate::uring) fn more(self) -> bool {
        self.more
    }

    /// Always `None`: there are no provided buffers.
    pub(in crate::uring) fn ring_buffer(self) -> Option<(u16, bool)> {
        None
    }

    /// Never asked: there is no zero-copy send.
    pub(in crate::uring) fn zc_copied(self) -> bool {
        false
    }

    /// For an accept: the new fd, which nobody owns yet, if it succeeded.
    pub(in crate::uring) fn accepted_fd(self) -> Option<RawFd> {
        (self.result >= 0).then_some(self.result)
    }
}
