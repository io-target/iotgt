# iotgt-io

A per-thread io_uring reactor for a Tokio current-thread runtime, in Rust.
It is the I/O layer of [`iotgt`](https://github.com/io-target/iotgt), and
can be used without it:

- **`QueueRuntime`** — one ring (`SINGLE_ISSUER | DEFER_TASKRUN`) and one
  Tokio runtime on the thread that made it. An idle thread waits in
  `io_uring_enter`, so submitting and waiting is one syscall.
- **`ops`** — operations as futures: sockets, files, block devices,
  zero-copy send, sleep, poll.
- **`bufring`**, **`sendbatch`** — a provided-buffer ring for multishot
  receive, and gathering sends.
- **`mailbox`** — the one way into a queue thread from another thread.

```rust
use iotgt_io::ops::{self, SharedFd};
use iotgt_io::{QueueRuntime, RingConfig};

fn main() -> std::io::Result<()> {
    let (a, b) = std::os::unix::net::UnixStream::pair()?;
    let rt = QueueRuntime::new(RingConfig::default())?;
    rt.block_on(async {
        let (a, b) = (SharedFd::new(a), SharedFd::new(b));
        let (sent, _) = ops::send(&a, Box::from(*b"hello"))?.await;
        assert_eq!(sent?, 5);
        let (received, buf) = ops::recv(&b, vec![0; 64].into_boxed_slice())?.await;
        assert_eq!(&buf[..received? as usize], b"hello");
        Ok(())
    })
}
```

[`examples/echo.rs`](examples/echo.rs) is a TCP echo server.

## Requirements

- Linux ≥ 6.15
- Rust ≥ 1.88

`RUSTFLAGS="--cfg iotgt_compio"` builds another driver in place of io_uring,
on [compio](https://github.com/compio-rs/compio)'s epoll driver and thread
pool. It needs no particular kernel, but a newer Rust (1.98 works, 1.91 does
not). It cannot do zero-copy send or multishot receive, and it is not meant
to be fast.

## Features

Both are off by default.

| Feature | Gives |
|---|---|
| `unstable` | the operations as plain structs (`request`, `ops::submit`), and multishot receive into a `BufRing` (`ops::recv_multi`, `RecvChunk`, and the methods of `BufRing` that count and return what was received) |
| `test-helpers` | internal counters and constructors for integration tests; never in production |

## Stability

From 0.1.0 on, releases follow Cargo's rules for semantic versions. Not
covered are the features `unstable` and `test-helpers` and the compio driver:
they may change in any release. `iotgt` turns `unstable` on, so a crate that
depends on `iotgt` sees those items too; that is no promise. `libc` 0.2 and
Tokio 1 are public dependencies. A release that needs a newer Rust or Linux is
a minor one.

## Rules it keeps

- No allocation, lock or atomic read-modify-write on the I/O path of the
  io_uring driver.
- The reactor owns what the kernel sees, not the future: an owned-buffer
  operation can be dropped at any time. Functions that take raw memory are
  `unsafe`, and say what the caller must keep alive.
- The reactor's internals are private.

The design is in
[`docs/architecture.md`](https://github.com/io-target/iotgt/blob/main/docs/architecture.md)
§4, with a TLA+ model of who owns an operation's memory.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
