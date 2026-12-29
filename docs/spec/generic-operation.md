# Spec: a generic operation layer in `iotgt::uring`

Issue [#81](https://github.com/io-target/iotgt/issues/81), step 1 of
[#80](https://github.com/io-target/iotgt/issues/80).

## Problem

Each constructor in `uring::ops` built its io_uring SQE itself, and three
places read io_uring's completion flags. A second I/O backend (#80) would
need a second copy of every constructor and future.

## Solution

One thin layer, private to `iotgt::uring`:

```
ops constructors --> request struct --> its `ToSqe` --> reactor --> Completion --> op futures
```

| Part | File | What it is |
|---|---|---|
| request structs | `request.rs` | which operation is wanted: one plain `Copy` struct per kind of operation (17), at most 40 bytes |
| `ToSqe` | `sqe.rs` | how io_uring does it: a trait with one method, the SQE of a request, and one `impl` per struct |
| `Completion` | `cqe.rs` | how it ended: a result number and a flags word (8 bytes), read only through methods |

The submit path is generic over `R: ToSqe`. The compiler picks the
translation by the type of the request, as it did for the closure that
built the SQE before this step. No code looks at a request to find out
which kind it is.

A second backend adds a trait of its own, an `impl` of it for each
struct, and its own reactor. `ops.rs` stays as it is; `op.rs` names the
trait and the reactor, so it must pick those of the backend. A build without the
`io_uring` crate also needs its own `Completion`, with the same methods.

### Requests

- Every constructor builds one, the io_uring-only ones included. None of
  them changes its signature.
- A request owns no memory. Its pointers follow the contract of the
  constructor that built it. What an op itself keeps alive stays in the
  slab entry.
- No request names a type of the `io_uring` crate. `Timeout` points to a
  timespec of our own, with the kernel's layout.
- Constructors share a struct if they differ only in who owns the memory
  (`recv`, `recv_raw`), in one or many completions (`accept`,
  `accept_multi`), or in a registered buffer (`readv_at_raw`,
  `readv_fixed_at_raw`). The last two are a field of the struct; the owner
  of the memory is in the op's `Resources`.
- There is no enum of the requests. io_uring hands the SQE to the kernel
  at once and never keeps a request. A backend that must keep one until
  its fd is ready wraps the structs in an enum of its own.

| Struct | Built by |
|---|---|
| `Read`, `Write` | `read_at`, `read_at_raw`; `write_at`, `write_at_raw` |
| `Readv`, `Writev` | `readv_at_raw`, `readv_fixed_at_raw`; `writev_at_raw`, `writev_fixed_at_raw` |
| `Fsync`, `Fallocate`, `BlockDiscard` | `fsync`, `fallocate`, `block_discard` |
| `Recv`, `RecvMsg`, `RecvMulti` | `recv`, `recv_raw`; `recvmsg_raw`; `recv_multi` |
| `Send`, `SendMsg` | `send`; `send_vectored`, `sendmsg_raw` |
| `SendMsgZc`, `SendZcVecFixed` | `sendmsg_zc_raw`, `send_zc_vec_fixed_raw` |
| `Accept`, `Poll` | `accept`, `accept_multi`; `poll_add`, `poll_add_multi` |
| `Timeout` | `sleep` |

The class an op is counted under (`SqeClass`) is passed beside the
request: `read_at` and `read_at_raw` build one struct, but only the second
counts as a storage read.

### `ToSqe`

- The trait is `pub(in crate::uring)`, so the set of requests is closed:
  no other module can add one.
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
2. No file in `uring` but `sqe.rs` names an io_uring opcode for an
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

## Not in this step

- Any compio code or dependency, and Windows.
- Any change to the signatures in `uring::ops`, to the op lifecycle or to
  `Reactor.model`.

## Later: making the layer public

1. The request structs and `Completion` become public. The trait that
   marks a request stays sealed, so that only this crate can add one.
2. One `pub unsafe fn` submits any request and returns the op future. Its
   safety contract is the pointer rule that the constructors have today.
3. Last, and only if someone needs it: a backend trait, so that a backend
   can live outside this crate.

It waits because public requests freeze their fields and their pointer
contract, because the reactor's cancellation safety must then hold for
requests we did not write, and because the second backend should first show
that the shape is right.
