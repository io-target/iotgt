//! Why a fixed-buffer or fixed-file registration failed.

use std::io;

/// Why a buffer or file has no slot in the ring's fixed tables.
///
/// Fatal to [`Queue::install`](crate::queue::Queue::install); a backend file
/// falls back to its plain (non-registered) fd. The text says what the user
/// can change. `Copy`, so a failed file registration is memoized without
/// allocating.
///
/// Converting to [`io::Error`] keeps this error, and so its text, as the
/// inner error. [`io::Error::raw_os_error`] is then `None`: for the errno,
/// downcast [`io::Error::get_ref`] to this type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RegisterError {
    /// The calling thread has no live [`QueueRuntime`](crate::uring::QueueRuntime).
    NoReactor,
    /// The kernel lacks the fixed ops (`READV_FIXED`/`WRITEV_FIXED`, Linux
    /// 6.15) or the sparse table they need.
    Unsupported,
    /// Every slot of this ring's table is taken.
    TableFull,
    /// The kernel refused the registration with this errno. For a buffer,
    /// `ENOMEM` is nearly always the lock limit (`RLIMIT_MEMLOCK`, `ulimit
    /// -l`), which one user's rings share. `EFAULT` is a bad or empty range,
    /// or one past the kernel's limit for a single buffer: 1 GiB, 1 TiB on
    /// newer kernels. `EMFILE` means the table itself was refused at ring
    /// setup, because it is larger than `RLIMIT_NOFILE`.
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
            RegisterError::Unsupported => f.write_str(
                "kernel lacks io_uring vectored fixed buffers: upgrade to Linux 6.15 or later",
            ),
            RegisterError::TableFull => f.write_str("io_uring fixed table full"),
            // The OS's text for the errno, e.g. "Cannot allocate memory (os error 12)".
            RegisterError::Refused(errno) => {
                write!(
                    f,
                    "kernel refused the io_uring registration: {}",
                    io::Error::from_raw_os_error(*errno)
                )?;
                match *errno {
                    libc::ENOMEM => f.write_str(": raise RLIMIT_MEMLOCK (ulimit -l)"),
                    libc::EFAULT => {
                        f.write_str(": one buffer is limited to 1 GiB (1 TiB on newer kernels)")
                    }
                    libc::EMFILE => f.write_str(": raise RLIMIT_NOFILE (ulimit -n)"),
                    _ => Ok(()),
                }
            }
        }
    }
}

impl std::error::Error for RegisterError {}

impl From<RegisterError> for io::Error {
    fn from(err: RegisterError) -> io::Error {
        let kind = match err {
            RegisterError::Refused(errno) => io::Error::from_raw_os_error(errno).kind(),
            RegisterError::Unsupported => io::ErrorKind::Unsupported,
            RegisterError::NoReactor | RegisterError::TableFull => io::ErrorKind::Other,
        };
        io::Error::new(kind, err)
    }
}
