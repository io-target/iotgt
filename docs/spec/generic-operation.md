# Spec: a generic operation layer in `iotgt_io`

Issue [#81](https://github.com/io-target/iotgt/issues/81), part of
[#80](https://github.com/io-target/iotgt/issues/80): the requests, a second
driver that uses them, and a public way to submit one.

## Problem

Each constructor in `uring::ops` built its io_uring SQE itself, and three
places read io_uring's completion flags. A second I/O backend (#80) would
need a second copy of every constructor and future.

## Solution

One thin layer in `iotgt_io` (then a module of `iotgt`):

```
ops constructors --> request struct --> its `ToSqe` --> reactor --> Completion --> op futures
```

| Part | File | What it is |
|---|---|---|
| request structs | `request.rs` | which operation is wanted: one plain `Copy` struct per kind of operation (19), at most 40 bytes |
| `ToSqe` | `sqe.rs` | how io_uring does it: a trait with one method, the SQE of a request, and one `impl` per struct |
| `Completion` | `cqe.rs` | how it ended: a result number and a flags word (8 bytes), read only through methods |

The submit path is generic over `R: ToSqe`. The compiler picks the
translation by the type of the request, as it did for the closure that
built the SQE before this step. No code looks at a request to find out
which kind it is.

A second backend adds a trait of its own, an `impl` of it for each
struct, its own reactor and its own `Completion`, with the same methods.
`iotgt-io/src/lib.rs` picks the backend; `ops.rs` and `op.rs` do not know which
one it is.

### Requests

- Every constructor builds one, the io_uring-only ones included. None of
  them changes its signature.
- A request owns no memory. Its pointers follow the contract of the
  constructor that built it. What an op itself keeps alive stays in the
  slab entry.
- No request names a type of the `io_uring` crate. `Timeout` points to a
  timespec of our own, with the kernel's layout.
- Constructors share a struct if they differ only in who owns the memory
  (`recv`, `recv_raw`), or in a registered buffer (`readv_at_raw`,
  `readv_fixed_at_raw`), which is a field of the struct. The owner of the
  memory is in the op's `Resources`. One or many completions (`accept`,
  `accept_multi`) are two structs, as they need two kinds of future.
- There is no enum of the requests. io_uring hands the SQE to the kernel
  at once and never keeps a request. A backend that must keep one until
  its fd is ready wraps the structs in an enum of its own.

| Struct | Built by |
|---|---|
| `Read`, `Write` | `read_at`, `read_at_raw`; `write_at`, `write_at_raw` |
| `Readv`, `Writev` | `readv_at_raw`, `readv_fixed_at_raw`; `writev_at_raw`, `writev_fixed_at_raw` |
| `Fsync`, `Fallocate`, `BlockDiscard` | `fsync`, `fallocate`, `block_discard` |
| `Recv`, `RecvMsg`, `RecvMulti` | `recv`, `recv_raw`; `recvmsg_raw`; `recv_multi` |
| `Send`, `SendMsg` | `send`; `sendmsg_raw` |
| `SendMsgZc`, `SendZcVecFixed` | `sendmsg_zc_raw`, `send_zc_vec_fixed_raw` |
| `Accept`, `AcceptMulti` | `accept`; `accept_multi` |
| `Poll`, `PollMulti` | `poll_add`; `poll_add_multi` |
| `Timeout` | `sleep` |

The class an op is counted under (`SqeClass`) is a hidden constant of
`Request`. `read_at` and `write_at` count as "other" all the same: only the
raw forms are storage reads and writes.

### `ToSqe`

- The trait has no path outside `iotgt-io`, so the set of requests is closed:
  nobody else can add one.
- Each `impl` is a few lines. One helper names the file of an SQE, a raw
  fd or a registered one, so that no `impl` repeats it.
- The submit path carries `#[inline(always)]` only where the speed check
  below needs it. The pull request says which remain, and why.

### `Completion`

| Method | Answer |
|---|---|
| `io()` | the count, or the OS error |
| `more()` | whether more completions of this op follow |
| `ring_buffer()` | the id of the provided buffer that was filled, and whether the kernel goes on filling it |
| `zc_copied()` | for the notification of a zero-copy send: whether the data was copied after all |
| `accepted_fd()` | for an accept: the new fd, if it succeeded |

Nothing is decoded unless a caller asks.

## The reactor in two parts

| File | What it has |
|---|---|
| `common.rs` | what does not name io_uring: the counters, `SqeClass`, `RingConfig`, the limits, the slot tables, the park-probes, `Features`, the thread's current reactor |
| `reactor.rs`, `sqe.rs`, `probe.rs`, `cqe.rs` | the io_uring driver |

`Reactor` is the driver's struct. `common.rs` has those of its methods that
use only the fields that every driver has.

## The compio driver

**How it is chosen.** By `--cfg iotgt_compio`, not by a Cargo feature.
Features stay additive, and `--all-features` still builds the io_uring
driver. `compio-driver` and `compio-buf` are dependencies only under that
cfg, so the MSRV and every feature combination are untouched. `Cargo.lock`
lists them all the same.

**Which compio.** `compio-driver` 0.12.8 with only the feature `polling`,
and `compio-buf` 0.8.4, from crates.io. A crate with a git dependency
cannot be published.

**What it has**, under `iotgt-io/src/compio/`:

- its own trait, `ToCompio`: a request to the compio op that does it. The
  submit path names the driver's trait through one alias, `Lower`;
- a few ops of our own, for the requests that no op of compio fits;
- its own reactor: a `Proactor` per thread, polled from Tokio's
  `on_thread_park` as the ring is. The mailbox wakes it;
- its own `Completion`, with the same methods.

**One rule for a request that a driver cannot do.** It has a `Lower` on every
driver, so callers are written once. Submitting it returns
`io::ErrorKind::Unsupported`; nothing is queued, and no slab entry is kept.
`probe()` says so beforehand. On compio these are `RecvMulti`, `SendMsgZc`
and `SendZcVecFixed`, and a `Poll` for other events than `POLLIN` or
`POLLOUT` alone, which `probe()` has no field for.

**`Readv` and `Writev` on a registered buffer** run as plain `preadv2` and
`pwritev2`. Registering a buffer succeeds but pins nothing. Their callers
have no other path: a queue does not start without its buffer.

**`Fallocate` and `BlockDiscard`** run `fallocate(2)` and the `BLKDISCARD`
ioctl on compio's own thread pool.

**A file op must not reach another file.** A job on the pool may start after
its future is dropped and its fd closed, and another file may have the
number by then. So each file op duplicates its fd when it is submitted, and
the slab entry holds the duplicate. io_uring needs no such thing.

**Kept:** cancellation safety. What a dropped future leaves behind stays in
the slab entry, as on io_uring, until compio has dropped the op.

**Given up on this driver:** zero allocation per op, registered buffers and
files, zero-copy send.

## The public interface

```rust
pub trait Request: Lower { type Op; }   // sealed: `Lower` has no public path

pub unsafe fn submit<R: Request>(request: &R) -> io::Result<R::Op>;
```

- `R::Op` is the future: of one completion, or a stream of them. The type of
  the request says which, so `Accept` and `Poll` each have a second struct
  for the multishot form. It is the future that the function in `ops`
  returns, so an accept gives an `OwnedFd`, and a dropped one closes the
  connection.
- `submit` keeps nothing alive. Its safety contract is that the memory and
  the fd of the request stay valid until the op completes, even if the
  future is dropped.
- The functions in `ops` that own nothing are one line over it. Those that
  take a `SharedFd` go through a private form of it that also keeps the fd.
  `read_at`, `write_at`, `recv`, `send` and `sleep` own
  memory and submit directly.
- All request structs are public but `RecvMulti`: only the reader of a
  provided-buffer ring may use one. Since
  [#88](https://github.com/io-target/iotgt/issues/88) they and `submit` are
  public only with the feature `unstable`, and `Completion` is private.
- `ToSqe` and `ToCompio` have no public path, so no operation comes from
  outside, and no item of our documented API has an `io_uring` type.

## Why structs and a private trait

| | structs + `ToSqe`, chosen at compile time | `enum Request` + one `match` | `Box<dyn Operation>` |
|---|---|---|---|
| Memory per op | none | none | one allocation |
| Finding the translation | by type, at compile time | a `match` at run time, free only if the whole submit path is inlined | a call through a pointer |
| A new backend | new files | new files | an edit of every op |
| A new op | one struct; a backend without its `impl` does not build, as `ops.rs` submits it | one variant; a backend without its arm does not build | one new type |
| Keeping a request for later | the backend that needs it adds an enum | built in | built in |

The first version of this step used the enum. Its translator was one
`match` of 150 lines, and it kept the speed of `main` only with
`#[inline(always)]` on the whole submit path: as a call it cost a read at
queue depth 32 2 to 3.5%.

## Acceptance

1. Each commit builds and passes the tests alone.
2. No file in `iotgt-io` but `sqe.rs` names an io_uring opcode for an
   operation. The reactor and the feature probe keep the ones they use for
   cancel and probing.
3. No file but `cqe.rs` reads io_uring flag bits or calls
   `io_uring::cqueue::*`.
4. `cargo test`, `cargo clippy --all-targets`, every feature combination in
   CI, `cargo doc` and `testing/tlc.sh` pass. `Reactor.model` is unchanged
   except for `src:` line references.
5. A unit test gives each `Completion` method flag bits and a result number.
6. 512-byte reads from `/dev/zero` under Tokio at queue depth 1 and 32,
   median of 7 runs: both within 2% of `main`.
7. `iotgt-nvme` builds unchanged.
8. No `enum` of the requests, and no `match` on the kind of a request.
9. No sibling module names a driver (`tests/layering.rs`).
10. With `--cfg iotgt_compio` the crate builds without warnings with
    `control,harness`, and `uring_echo`, `uring_drop_stress`,
    `blk_frontend` and the backend tests pass, deallocate and write-zeroes
    on a regular file included.
11. There, a test submits each request that compio cannot do and gets
    `Unsupported`, through its function and through `submit`; and one drops the future of a file op, closes the fd, and
    shows that the op did not touch another file.
12. On both drivers a doc test and `iotgt-io/tests/uring_submit.rs` submit requests
    through the public `submit`.
13. The compio driver's speed for the reads of point 6 is reported. There is
    no bar for it.

## Not in this step

- compio on Windows or macOS, RDMA on compio, tuning it, and a TLA+ model of
  its reactor.
- Any change to the signatures that `uring::ops` has, to the op lifecycle or to
  `Reactor.model`.

## Later

Only if someone needs it: a driver trait, so that a driver can live outside
this crate. And whether the cfg should turn on by itself where the target is
not Linux.
