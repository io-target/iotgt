# iotgt

A protocol-neutral storage-target engine on io_uring, in Rust. It holds
what a storage frontend (a block protocol over TCP or RDMA) composes:

- **engine** — the queue engine: a fixed command-slot array with one
  persistent task per tag, a per-queue buffer pool, connection permits,
  the `Backend` trait. No IO, no dependencies.
- **cpus** — locality-aware even CPU grouping (NUMA / cluster / SMT)
  for pinning queue threads.
- **stream** — the zero-copy-aware gather-send harness (`StreamSender`)
  and recv byte source (`StreamReader`) for stream transports.
- **queue** — the queue lifetime `Queue<C, W>`: install, one task per
  command slot, drain-or-leak teardown.
- **backend** — null, memory and file / block-device backends; a
  frontend can add its own by implementing `Backend`
  ([`examples/custom_backend.rs`](examples/custom_backend.rs)).
- **control** — a Unix-socket JSON control server; protocols register
  their own ops.
- **harness** — the queue-thread pool, connection routing, stats and
  CPU pinning, generic over a `Transport`.
- **rdma** — an RDMA verbs / RDMA-CM layer: CM listener, reactor-driven
  CQ reaping, work-request helpers and stats.

All I/O goes through [`iotgt-io`](iotgt-io/README.md), a crate of its own in
this repository: a per-thread io_uring reactor (`SINGLE_ISSUER |
DEFER_TASKRUN`) and op futures under a Tokio current-thread runtime; idle
waits are one `submit_and_wait`. Cross-thread entry goes only through a
mailbox. `iotgt`'s signatures carry `iotgt_io` types, so a frontend depends
on both crates. `iotgt` turns on the feature `unstable` of `iotgt-io`, so a
frontend sees those items too; they may change in any release
([Stability](iotgt-io/README.md#stability)).

The library names no protocol: a frontend plugs in through the
`Transport` trait (harness), `CtlOps` (control) and `CmAdmit` (RDMA
listener). The steady-state IO path does no allocation, takes no locks
and does no atomic read-modify-write.

## Features

| Feature | Default | Gives |
|---------|---------|-------|
| `control` | on | the control socket and backend selection |
| `harness` | on | the queue-thread pool (implies `control`) |
| `rdma` | on | the RDMA verbs/CM layer |
| `test-helpers` | off | internal counters and loopback scaffolding for integration tests; never in production |

`rdma` links the system rdma-core and runs bindgen at build time: it
needs the rdma-core headers (`libibverbs-dev`, `librdmacm-dev`) and
libclang (`libclang-dev`). Without RDMA, depend on it with default
features off:

```toml
iotgt = { version = "0.1", default-features = false, features = ["control", "harness"] }
iotgt-io = "0.1"
```

## Requirements

- Linux ≥ 6.15 (vectored fixed buffers, `READV_FIXED`/`WRITEV_FIXED`)
- `CAP_IPC_LOCK`, or an `RLIMIT_MEMLOCK` (`ulimit -l`) with headroom above
  the data pools of all connections: a connection whose pool cannot be
  registered with io_uring is refused. The limit is per user, and recv
  rings, zero-copy sends in flight, pools still being torn down and, on
  some kernels, the io_uring rings count against it too. The usual 8 MiB
  is too small for the default pool (8 MiB)
- Rust ≥ 1.88
- for the `rdma` feature: rdma-core headers and libclang (see
  [Features](#features))

## A minimal frontend

The test-only `blk` frontend,
[`tests/blk_common/mod.rs`](tests/blk_common/mod.rs), is the smallest
complete `Transport`: a TCP block protocol (read, write, flush) routed
`Route::Any`, a `Queue<BlkReq, BlkReply>` fed by a `StreamReader`,
commands executed through the `Backend` trait, and its own control op.
[`tests/blk_frontend.rs`](tests/blk_frontend.rs) runs it end to end.
[`examples/blk_target.rs`](examples/blk_target.rs) starts it on a real
port, drives one client session and reads the control socket:
`cargo run --example blk_target`.

[`iotgt-nvme`](https://github.com/io-target/iotgt-nvme), an NVMe/TCP and
NVMe/RDMA target, is the existing production frontend.

## Building and testing

```sh
cargo test                                                    # both crates; needs rdma-core
cargo test --no-default-features --features control,harness   # no rdma-core needed
cargo test -p iotgt-io                                        # the I/O layer alone
cargo doc --no-default-features --features control,harness --no-deps --open
```

## Documentation

- [`docs/architecture.md`](docs/architecture.md) — the as-built spec:
  thread model, reactor, command-slot lifecycle, transport contract,
  backends, control plane, module map.
- [`docs/stream-sender.md`](docs/stream-sender.md),
  [`docs/stream-reader.md`](docs/stream-reader.md) — walkthroughs of the
  send and recv harnesses.
- [`docs/roadmap.md`](docs/roadmap.md) — what comes next.

## Status

Early development. Not yet published on crates.io; both crates are set up
to be publishable (`cargo publish --dry-run` passes). Until a
release, depend on them from git:

```toml
iotgt = { git = "https://github.com/io-target/iotgt", default-features = false, features = ["control", "harness"] }
iotgt-io = { git = "https://github.com/io-target/iotgt" }
```

The earlier history is in the archived
[`io-target/ioutgt`](https://github.com/io-target/ioutgt) repository.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or
  <http://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or
  <http://opensource.org/licenses/MIT>)

at your option.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in the work by you, as defined in the Apache-2.0
license, shall be dual licensed as above, without any additional terms or
conditions.
