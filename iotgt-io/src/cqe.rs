use std::io;
use std::os::fd::RawFd;

/// Notification-CQE `res` bit set when a "zero-copy" send actually
/// copied. Bit 31 — notif results are raw flags, never an errno.
const NOTIF_ZC_COPIED: u32 = 1 << 31;

/// How one operation ended, or one step of an op that completes more than
/// once.
///
/// It stores the CQE as it came, but only this file knows what the bits mean.
#[derive(Debug, Clone, Copy)]
pub struct Completion {
    /// Raw CQE `res` field: ≥ 0 on success, `-errno` on failure.
    result: i32,
    /// Raw CQE flags (`IORING_CQE_F_*`).
    flags: u32,
}

impl Completion {
    pub(crate) fn new(result: i32, flags: u32) -> Completion {
        Completion { result, flags }
    }

    /// Convert the raw result into an `io::Result`, mapping negative
    /// values to their errno.
    pub fn io(self) -> io::Result<u32> {
        if self.result < 0 {
            Err(io::Error::from_raw_os_error(-self.result))
        } else {
            #[allow(clippy::cast_sign_loss)]
            Ok(self.result as u32)
        }
    }

    /// Whether the kernel will post further CQEs for this op
    /// (`IORING_CQE_F_MORE`, multishot).
    pub fn more(self) -> bool {
        io_uring::cqueue::more(self.flags)
    }

    /// The id of the provided buffer this completion filled, if it names one,
    /// and whether the kernel goes on filling that buffer
    /// (`IORING_CQE_F_BUF_MORE`).
    #[cfg(feature = "unstable")]
    pub fn ring_buffer(self) -> Option<(u16, bool)> {
        let bid = io_uring::cqueue::buffer_select(self.flags)?;
        Some((bid, io_uring::cqueue::buffer_more(self.flags)))
    }

    /// For the notification of a zero-copy send: whether the kernel copied
    /// the data after all.
    pub fn zc_copied(self) -> bool {
        self.result as u32 & NOTIF_ZC_COPIED != 0
    }

    /// For an accept: the new fd, which nobody owns yet, if it succeeded.
    pub fn accepted_fd(self) -> Option<RawFd> {
        (self.result >= 0).then_some(self.result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The kernel's `IORING_CQE_F_MORE`.
    const F_MORE: u32 = 1 << 1;

    #[test]
    fn methods_decode_result_and_flags() {
        let ok = Completion::new(512, 0);
        assert_eq!(ok.io().unwrap(), 512);
        assert!(!ok.more());
        assert!(!ok.zc_copied());
        assert_eq!(ok.accepted_fd(), Some(512));
        assert_eq!(Completion::new(0, 0).accepted_fd(), Some(0));

        let failed = Completion::new(-libc::ENOBUFS, 0);
        assert_eq!(failed.io().unwrap_err().raw_os_error(), Some(libc::ENOBUFS));
        assert_eq!(failed.accepted_fd(), None);

        assert!(Completion::new(1, F_MORE).more());
        assert!(Completion::new(i32::MIN, 0).zc_copied());
    }

    #[cfg(feature = "unstable")]
    #[test]
    fn ring_buffer_decodes_flags() {
        // More of the kernel's bits; the buffer id is in the upper half.
        const F_BUFFER: u32 = 1 << 0;
        const F_BUF_MORE: u32 = 1 << 4;

        assert_eq!(Completion::new(512, 0).ring_buffer(), None);
        let buffer = F_BUFFER | 7 << 16;
        let full = Completion::new(100, buffer);
        assert_eq!(full.ring_buffer(), Some((7, false)));
        assert!(!full.more());
        let partly = Completion::new(100, buffer | F_BUF_MORE | F_MORE);
        assert_eq!(partly.ring_buffer(), Some((7, true)));
        assert!(partly.more());
    }
}
