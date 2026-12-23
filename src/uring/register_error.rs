//! Why a fixed-buffer or fixed-file registration failed.

use std::io;

/// Why a buffer or file has no slot in the ring's fixed tables.
///
/// Never fatal to IO: the caller falls back to the plain (non-registered)
/// ops. `Copy`, so a failed file registration is memoized without
/// allocating.
///
/// Converting to [`io::Error`] keeps the kernel's errno
/// ([`io::Error::raw_os_error`]) for [`Refused`](Self::Refused).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RegisterError {
    /// The calling thread has no live [`QueueRuntime`](crate::uring::QueueRuntime).
    NoReactor,
    /// The kernel lacks the fixed ops or the sparse table they need.
    Unsupported,
    /// Every slot of this ring's table is taken.
    TableFull,
    /// The kernel refused the registration with this errno. For a buffer,
    /// `ENOMEM` is nearly always the lock limit (`RLIMIT_MEMLOCK`, `ulimit
    /// -l`), which one user's rings share. `EMFILE` means the table itself
    /// was refused at ring setup, because it is larger than
    /// `RLIMIT_NOFILE`.
    Refused(i32),
}

impl RegisterError {
    /// The kernel's answer to a registration into an existing table.
    pub(in crate::uring) fn refused(err: &io::Error) -> RegisterError {
        // The syscall wrapper always sets an errno; EIO only keeps this total.
        RegisterError::Refused(err.raw_os_error().unwrap_or(libc::EIO))
    }

    /// The kernel's answer to setting up a sparse table. `EINVAL` is how a
    /// kernel without the feature answers.
    pub(in crate::uring) fn no_table(err: &io::Error) -> RegisterError {
        match err.raw_os_error() {
            Some(libc::EINVAL) => RegisterError::Unsupported,
            _ => RegisterError::refused(err),
        }
    }
}

impl std::fmt::Display for RegisterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RegisterError::NoReactor => f.write_str("no io_uring reactor on this thread"),
            RegisterError::Unsupported => {
                f.write_str("kernel does not support io_uring fixed registration")
            }
            RegisterError::TableFull => f.write_str("io_uring fixed table full"),
            // The OS's text for the errno, e.g. "Cannot allocate memory (os error 12)".
            RegisterError::Refused(errno) => write!(
                f,
                "kernel refused the io_uring registration: {}",
                io::Error::from_raw_os_error(*errno)
            ),
        }
    }
}

impl std::error::Error for RegisterError {}

impl From<RegisterError> for io::Error {
    fn from(err: RegisterError) -> io::Error {
        match err {
            RegisterError::Refused(errno) => io::Error::from_raw_os_error(errno),
            RegisterError::Unsupported => io::Error::new(io::ErrorKind::Unsupported, err),
            RegisterError::NoReactor | RegisterError::TableFull => io::Error::other(err),
        }
    }
}
