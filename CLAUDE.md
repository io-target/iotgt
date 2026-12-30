# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working
with code in this repository.

## Project

`iotgt` is a protocol-neutral storage-target engine on io_uring, in Rust
(edition 2024, MSRV 1.88, Linux ≥ 6.15): one library crate, eight
modules, and below it the crate `iotgt-io` (`iotgt-io/`), its I/O layer.
Both are released together with one version number.
`docs/architecture.md` is the authoritative as-built spec — thread
model, reactor, command-slot lifecycle, transport contract, module map.
Keep it updated when behavior changes. `docs/roadmap.md` lists what comes
next.

`iotgt-nvme` (https://github.com/io-target/iotgt-nvme) is the NVMe/TCP
and NVMe/RDMA frontend built on it, in its own repository with its own
spec; it depends on the crates here by git tag.

The project is still early-stage, with a public GitHub repo:
refactoring and public-API changes are fine when they improve the design
— no deprecation shims or backward-compatibility layers needed.

## Commands

Run from the repository root.

```sh
cargo test                                   # unit + integration tests of both crates
cargo test -p iotgt-io                       # the I/O layer alone, as others get it; also with --features unstable|test-helpers|unstable,test-helpers
cargo test --test uring_echo                 # one integration test file
cargo test --test layering                   # the module DAG
cargo test --test blk_frontend               # the test-only blk frontend end to end
cargo check --no-default-features            # also: --features control|harness|rdma|test-helpers|verify, --all-features
cargo test --no-default-features --features control,harness   # no rdma-core needed
RUSTFLAGS="--cfg iotgt_compio" cargo test --no-default-features --features control,harness   # the compio driver of `iotgt-io`; use a CARGO_TARGET_DIR of its own
cargo clippy --all-targets
cargo fmt
cargo doc --no-default-features --features control,harness --no-deps
testing/tlc.sh                               # TLA+ models (*.model beside the code); needs java, cargo and io_uring
cargo publish --dry-run                      # both crates; never without --dry-run
scripts/public-api.sh                        # the public API of `iotgt-io` against iotgt-io/api/*.txt; --bless writes them. Needs a nightly and cargo-public-api
scripts/verus.sh                             # the Verus proofs; says which release to install
scripts/verus.sh rdma                        # also those in src/rdma; needs rdma-core
```

`iotgt-io` has two drivers: io_uring, and with `--cfg iotgt_compio` compio
(`iotgt-io/src/compio/`, architecture §4). Only `iotgt-io` may name either;
code above it is written once. A test that a driver cannot pass is ignored
with a reason (`#[cfg_attr(iotgt_compio, ignore = "…")]`).

Every feature combination must build without warnings (an import only
one feature uses is gated with it); CI (`.github/workflows/ci.yml`)
checks each one.

A change to a function with a `verus_spec` line, or to a `proof.rs`, must
also pass `scripts/verus.sh`, or in `src/rdma` `scripts/verus.sh rdma`.
In a module proved whole (`whole=` in that script, now `src/cpus`) every
function needs a contract, a `// MODEL:` or a `// TRUSTED:` line above it.
`docs/architecture.md` §11.1 says what is proven, what is trusted, and
where contracts and proofs go.

Lints are set for both crates in the root `Cargo.toml`'s
`[workspace.lints]`: `unsafe_op_in_unsafe_fn` is deny; `missing_docs`,
`undocumented_unsafe_blocks`, and
`clippy::cast_possible_truncation` are warn — new public items need doc
comments, new `unsafe` blocks need `// SAFETY:` comments.

## Module map

`iotgt-io` is the per-thread reactor (io_uring, or compio) with its op
futures, the mailbox and the Tokio park integration. It depends on no other
crate of this project. Two features, both off by default: `unstable` (the
request layer and the receive protocol, which `iotgt` turns on) and
`test-helpers`, turned on by that of `iotgt`. All else that is public is to
stay as it is once 0.1.0 is released: a new item that is not sure to last goes
behind `unstable`.

In `iotgt`, `control`, `harness` and `rdma` are default-on features
(`rdma` links the system rdma-core and needs libclang to build);
`test-helpers` exposes internal counters and the RDMA loopback scaffolding
(`iotgt::rdma::verbs`) to tests only; `verify` is internal, for the
Verus proofs, and the only one that brings in `vstd`. `iotgt-nvme` takes
`iotgt` with default features off, so its TCP-only build needs no
rdma-core. The modules of `iotgt`:

| Module | Role | May import |
|---|---|---|
| `engine` | queue engine: slots, buffer pool, permits, `Backend`, `QueueCore<C>`, limits | nothing (no `crate::` sibling, no external crate but `vstd` under `verify`) |
| `cpus` | locality-aware even CPU grouping (`spread_cpus`) | no sibling module |
| `stream` | `StreamSender` (gather/ZC send) and `StreamReader` (recv byte source) | `engine`, `iotgt_io` |
| `queue` | `Queue<C, W>`: install, one task per command slot, drain-or-leak teardown | `engine`, `iotgt_io` |
| `backend` | null / memory / file backends (`file` also serves block devices) | `engine`, `iotgt_io` |
| `rdma` | RDMA verbs / RDMA-CM layer: CM listener over a `CmAdmit` rule, CQ reaping, WR helpers, WR stats (feature `rdma`) | `engine`, `iotgt_io` |
| `control` | UDS JSON control server (`CtlOps`, `GET_STATS`) + backend selection (feature `control`) | `engine`, `backend`, `cpus` |
| `harness` | `spawn()`, `Transport` + `Route`, queue-thread pool, `ctl` client (feature `harness`) | `engine`, `cpus`, `control`, `iotgt_io` |

`tests/layering.rs` checks the table: a `crate::<sibling>` path it does
not allow fails, as does `iotgt_io` where it is not listed, and an
external crate other than `vstd` in `engine`. Module internals are
`pub(in crate::<module>)`; `pub(crate)` is only for an item one module
provides a sibling. The library names no protocol: the harness reaches protocol state only through a
`Transport`'s associated types (`Config`, `Port`, `Event`), the control
server only through `CtlOps`, and the RDMA listener only through
`CmAdmit`; `tests/blk_frontend.rs` runs the whole stack with a non-NVMe
protocol.

`src/engine/Slotq.model/` is a TLA+ model of the slot lifecycle in
`slotq.rs`, and `iotgt-io/src/Reactor.model/` one of the slab entries in
`op.rs` and `reactor.rs`: change model and code together.
`testing/tlc.sh` replays the traces of `tests/slotq_trace.rs` against the
first, and those of `iotgt-io/tests/uring_drop_stress.rs` against the second.
`src/queue/Teardown.model/` models the send list (`slotq.rs`), the pool's
`alloc_await` and `close` (`pool.rs`), `slot_loop` (`queue/slots.rs`) and
`shutdown` (`queue/teardown.rs`): change these together, too.

Threading (`harness`): a control thread on plain Tokio accepts, runs the
transport's handshake, and routes the connection to a pinned queue
thread by the returned `Route` (`Admin`, `Io(n)` → io thread `n % N`,
`Any` → round-robin). Each queue thread runs its own io_uring
(`SINGLE_ISSUER | DEFER_TASKRUN`) under a Tokio current-thread runtime
with no Tokio IO driver; the reactor hooks `on_thread_park` so idle waits
become one `submit_and_wait` syscall. Per connection, a transport's
`run_queue()` installs a `Queue`, which spawns one persistent task per
command slot ("task per tag"); the recv path, slot tasks and send path
meet only in the queue's slot engine and send list.

## Invariants — do not break

- **Zero steady-state allocation, zero locks, zero atomic RMW on the IO
  path** (of the io_uring driver; compio allocates and locks). All slots/buffers/tasks are preallocated at queue install.
- **Cross-thread communication into a queue thread goes only through its
  mailbox** (`iotgt_io::mailbox`). Queue-thread handles are deliberately not
  `Send`; the type system enforces this rule.
- **Reactor cancellation safety**: the slab entry, not the op future,
  owns kernel-visible resources. A future dropped mid-flight orphans its
  entry; the entry is freed only on the terminal CQE. Anything touching
  `iotgt_io` op lifecycles must preserve this (stress-tested by
  `iotgt-io/tests/uring_drop_stress.rs`). The reactor internals
  (`Reactor::current`, `submit_op`, the slab, `Op`/`MultiOp`/`OpEntry`,
  `ToSqe`, `ToCompio`) are private to `iotgt-io`: `iotgt` cannot
  reach them. Public, with the feature `unstable`, are the request structs
  and `ops::submit`, which is `unsafe`: it keeps nothing alive for its caller.
- **The module DAG above holds** (`tests/layering.rs`). `engine` stays
  dependency-free (but `vstd`, under `verify`) and in particular must not
  import `iotgt_io`; the pieces that need both live in their own modules
  (`stream`, `queue`).
