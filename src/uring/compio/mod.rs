//! The driver on [compio](https://github.com/compio-rs/compio), built with
//! `--cfg iotgt_compio` in place of the io_uring one.
//!
//! It exists to keep the layer above it free of io_uring, not for speed. A
//! socket op waits in epoll and then makes one non-blocking call. A file op
//! runs on compio's thread pool. What differs from io_uring:
//!
//! - Each op allocates, and each file op also duplicates its fd. There are no
//!   registered files. Registering a buffer succeeds but pins nothing, and the
//!   ops that name one do plain vectored I/O.
//! - Zero-copy send and multishot recv return `Unsupported`, and
//!   [`probe()`](crate::uring::probe) says so. A transport must ask it before
//!   it turns zero-copy send on: `StreamSender` does not fall back to a plain
//!   send if the submit itself fails, and the connection ends.
//! - `read_at` and `write_at` need a file that can seek: a pipe or a socket
//!   gives `ESPIPE`.
//! - `recvmsg_raw` does not wait until its iovecs are full.
//! - A poll waits for `POLLIN` or for `POLLOUT`; both at once, or any other
//!   event, return `Unsupported`.
//! - A one-shot poll of a TCP socket for `POLLIN` keeps the thread busy from
//!   the time an out-of-band byte arrives until normal data does: compio's
//!   epoll waits for both.
//! - A listener that anyone else accepts from, too, must be `O_NONBLOCK`. If
//!   another one takes the connection first, `accept4` blocks the queue thread.
//! - A file op that has started cannot be cancelled: its entry stays until the
//!   call returns.
//! - Each file op holds a second fd until it is reaped, so `RLIMIT_NOFILE` must
//!   leave room for all that are in flight. Without it they fail with `EMFILE`.
//!   A sleep needs no fd.
//! - The pool has at most 256 threads per queue thread. If all are busy, the
//!   next file op waits for one, and the queue thread with it. The pool's
//!   threads inherit the CPU affinity of the queue thread.
//! - If the pool needs a new thread and the process may not start one, the file
//!   op ends with `EAGAIN`. compio panics then; the driver catches that, but the
//!   panic's message is printed, and a build with `panic = "abort"` ends there.

pub(in crate::uring) mod cqe;
pub(in crate::uring) mod lower;
mod ops;
pub(in crate::uring) mod probe;
pub(in crate::uring) mod reactor;
