# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working
with code in this repository.

## Project

`iotgt` is a protocol-neutral storage-target engine on io_uring, in Rust
(edition 2024, MSRV 1.88, Linux ≥ 6.15): one library crate, nine
modules. `docs/architecture.md` is the authoritative as-built spec —
thread model, reactor, command-slot lifecycle, transport contract,
module map. `docs/roadmap.md` lists what comes next.

Update `docs/architecture.md` only when a commit changes the
architecture (one of the topics above), and do it in that same commit.
Do not touch it in a plain commit: bug fix, refactoring inside a module,
tests, tuning, cleanup.

`iotgt-nvme` (https://github.com/io-target/iotgt-nvme) is the NVMe/TCP
and NVMe/RDMA frontend built on it, in its own repository with its own
spec; it depends on this crate by git tag.

The project is still early-stage, with a public GitHub repo:
refactoring and public-API changes are fine when they improve the design
— no deprecation shims or backward-compatibility layers needed.

## Commands

Run from the repository root.

```sh
cargo test                                   # unit + integration tests
cargo test --test uring_echo                 # one integration test file
cargo test --test layering                   # the module DAG
cargo test --test blk_frontend               # the test-only blk frontend end to end
cargo check --no-default-features            # also: --features control|harness|rdma|test-helpers, --all-features
cargo test --no-default-features --features control,harness   # no rdma-core needed
cargo clippy --all-targets
cargo fmt
cargo doc --no-default-features --features control,harness --no-deps
cargo publish --dry-run                      # never without --dry-run
```

Every feature combination must build without warnings (an import only
one feature uses is gated with it); CI (`.github/workflows/ci.yml`)
checks each one.

Lints are set in `Cargo.toml`'s `[lints]`: `unsafe_op_in_unsafe_fn` is
deny; `missing_docs`, `undocumented_unsafe_blocks`, and
`clippy::cast_possible_truncation` are warn — new public items need doc
comments, new `unsafe` blocks need `// SAFETY:` comments.

## Module map

`control`, `harness` and `rdma` are default-on features (`rdma` links the
system rdma-core and needs libclang to build); `test-helpers`
exposes internal counters and the RDMA loopback scaffolding
(`iotgt::rdma::verbs`) to tests only. `iotgt-nvme` takes `iotgt` with
default features off, so its TCP-only build needs no rdma-core.

| Module | Role | May import |
|---|---|---|
| `engine` | queue engine: slots, buffer pool, permits, `Backend`, `QueueCore<C>`, limits | nothing (no `crate::` sibling, no external crate) |
| `uring` | per-thread io_uring reactor + op futures, mailbox, Tokio park integration | no sibling module |
| `cpus` | locality-aware even CPU grouping (`spread_cpus`) | no sibling module |
| `stream` | `StreamSender` (gather/ZC send) and `StreamReader` (recv byte source) | `engine`, `uring` |
| `queue` | `Queue<C, W>`: install, one task per command slot, drain-or-leak teardown | `engine`, `uring` |
| `backend` | null / memory / file backends (`file` also serves block devices) | `engine`, `uring` |
| `rdma` | RDMA verbs / RDMA-CM layer: CM listener over a `CmAdmit` rule, CQ reaping, WR helpers, WR stats (feature `rdma`) | `engine`, `uring` |
| `control` | UDS JSON control server (`CtlOps`, `GET_STATS`) + backend selection (feature `control`) | `engine`, `backend`, `cpus` |
| `harness` | `spawn()`, `Transport` + `Route`, queue-thread pool, `ctl` client (feature `harness`) | `engine`, `uring`, `cpus`, `control` |

`tests/layering.rs` checks the table: a `crate::<sibling>` path it does
not allow fails, as does an external crate in `engine`. Module internals
are `pub(in crate::<module>)`; `pub(crate)` is only for an item one
module provides a sibling. The library names no protocol: the harness
reaches protocol state only through a `Transport`'s associated types
(`Config`, `Port`, `Event`), the control server only through `CtlOps`,
and the RDMA listener only through `CmAdmit`; `tests/blk_frontend.rs`
runs the whole stack with a non-NVMe protocol.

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
  path.** All slots/buffers/tasks are preallocated at queue install.
- **Cross-thread communication into a queue thread goes only through its
  mailbox** (`iotgt::uring`). Queue-thread handles are deliberately not
  `Send`; the type system enforces this rule.
- **Reactor cancellation safety**: the slab entry, not the op future,
  owns kernel-visible resources. A future dropped mid-flight orphans its
  entry; the entry is freed only on the terminal CQE. Anything touching
  `iotgt::uring` op lifecycles must preserve this (stress-tested by
  `tests/uring_drop_stress.rs`). The reactor internals
  (`Reactor::current`, `submit_op`, the slab, `Op`/`MultiOp`/`OpEntry`)
  are `pub(in crate::uring)`: no sibling module may reach them.
- **The module DAG above holds** (`tests/layering.rs`). `engine` stays
  dependency-free and in particular must not import `uring`; the pieces
  that need both live in their own modules (`stream`, `queue`).

## Agent skills

### Issue tracker

Issues and specs live as GitHub issues on `io-target/iotgt`, via the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

The five default triage labels, each named after its role (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: one `GLOSSARY.md` and `docs/adr/` at the repo root, created only when needed. See `docs/agents/domain.md`.
