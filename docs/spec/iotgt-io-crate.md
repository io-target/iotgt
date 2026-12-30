# Spec: `iotgt::uring` as a crate of its own, `iotgt-io`

Issue [#84](https://github.com/io-target/iotgt/issues/84).

## Problem

`iotgt::uring` is a complete I/O layer: a per-thread reactor, op futures, a
generic request layer with two drivers, a mailbox and the Tokio park hook. It
imports no sibling module, but it can only be used by taking all of `iotgt`.

## Solution

`src/uring` becomes the crate `iotgt-io` in the same repository. `iotgt` is
its first user. This change is a move: no behaviour changes.

```
iotgt/                  workspace root, and still the package `iotgt`
├── Cargo.toml          [package] iotgt + [workspace], shared edition, MSRV, licence, lints
├── src/                engine, cpus, stream, queue, backend, rdma, control, harness
├── tests/              what needs more than iotgt-io
└── iotgt-io/
    ├── Cargo.toml      io-uring, libc, slab, tokio (rt); compio under cfg(iotgt_compio)
    ├── README.md
    ├── src/            today's src/uring, its submodules at the top level
    │   └── Reactor.model/
    ├── tests/          the tests that name only this crate
    └── examples/echo.rs
```

## Decisions

| Topic | Decision |
|---|---|
| Goal | A crate that stands alone and can be published; `iotgt` is its first user. |
| What moves | Exactly `src/uring`, whole, with `Reactor.model`. `StreamReader` and `StreamSender` stay in `iotgt`. |
| Old path | No re-export. `iotgt::uring` no longer exists; every caller names `iotgt_io`. |
| Paths | Today's submodules are the top level: `iotgt_io::ops`, `::request`, `::mailbox`, `::bufring`, `::probe`, and so on. No module is named `uring`. |
| Features | `iotgt-io` has `test-helpers`; `iotgt`'s `test-helpers` turns it on. Since [#88](https://github.com/io-target/iotgt/issues/88) also `unstable`, which `iotgt` always turns on. `verify` and `vstd` stay in `iotgt`. |
| compio | The dependency and its code move with the crate. The switch stays `--cfg iotgt_compio`. |
| Versions | `iotgt-io` is 0.1.0 with `publish = true`. `iotgt` depends on it by path plus version, since #88 on exactly that version (`=0.1.0`). Both are released together with one version number. Nothing is published in this change. |
| Users of `iotgt` | They depend on both crates, since `iotgt`'s signatures carry `iotgt_io` types. `iotgt`'s README says so. |

## Items that become public

`stream`, `queue`, `backend`, `rdma` and `harness` use 16 items that are
`pub(crate)` today. A crate boundary has no such visibility.

| Item | Becomes | Why |
|---|---|---|
| `BufRing::recv_advance`, `BufRing::recv_done` | `pub unsafe fn` with a `# Safety` section, like `BufRing::release` | A wrong call lets safe code read memory the kernel rewrites. `StreamReader` calls them in `unsafe` blocks with a `// SAFETY:` line. |
| `RecvChunk`, `RecvMultiOp`, `RecvMultiOp::next`, `ops::recv_multi`, `BufRing::recv_off`, `::bgid`, `::provide_gen`, `::wait_for_provide` | documented `pub` | They read or wait. The data is reached only through `BufRing::buf`, a raw pointer. |
| `register_fixed_buffer` (already `unsafe`), `fixed_buffers_free`, `fixed_file_index`, `reactor_stats`, `reset_reactor_stats`, `SharedFd::from_arc` | documented `pub` | Harmless from outside. Their `harness` gates go; they only kept dead-code warnings away. |

The request struct `RecvMulti` stays private.

Since #88 the second row, `recv_advance` and `recv_done` are public only with
the feature `unstable`, and `ops::recv_multi` is `unsafe`: a ring has one
consumer.

The guard doc tests in `src/lib.rs` follow: for the two `unsafe` functions
they now show that a call without `unsafe` does not compile; those for the
other items are removed; those about items that stay private move to
`iotgt-io`.

## Tests, model and CI

- **Move to `iotgt-io`:** the 12 `tests/uring_*.rs` files that name only
  `uring`, `examples/echo.rs`, the unit tests inside the module, and
  `Reactor.model`.
- **Stay in `iotgt`:** `tests/uring_register_error.rs` (needs `queue`), the
  `StreamReader` and `StreamSender` tests, everything else.
- **`tests/layering.rs`:** `uring` leaves the module table. The crate
  `iotgt_io` is allowed in `stream`, `queue`, `backend`, `rdma` and `harness`,
  and nowhere else.
- **`testing/tlc.sh`:** runs the drop stress test with `-p iotgt-io` and reads
  the model at its new path.
- **CI:** the same jobs. fmt, clippy and tests run with `--workspace`; the
  feature matrix adds `-p iotgt-io` with and without `test-helpers`; the
  compio and MSRV jobs cover both crates; `cargo publish --dry-run` runs for
  `iotgt-io`, and `iotgt` gets `cargo package --list` until `iotgt-io` is on
  crates.io.

## Rules `iotgt-io` keeps

- No allocation, lock or atomic read-modify-write on the I/O path of the
  io_uring driver.
- The slab entry, not the op future, owns what the kernel sees.
- Reactor internals (`Reactor::current`, `submit_op`, the slab, `Op`,
  `MultiOp`, `OpEntry`, the driver traits) are `pub(crate)`.
- Linux ≥ 6.15 for the io_uring driver; MSRV 1.88 without the compio cfg.
- New: `iotgt-io` depends on no other crate of this project.

## Commits

One pull request. Each commit builds and passes the tests alone.

1. In the single crate: the 16 items become public as the table says, the
   guard tests change. No file moves.
2. The move: workspace, `iotgt-io/`, paths, tests, model, CI, `layering.rs`.
   Git should show the files as renames.
3. Documents: `docs/architecture.md` (one document for both crates; the
   reactor section names its crate), `iotgt-io/README.md`, `README.md`,
   `CLAUDE.md`.

## Acceptance

- [ ] `cargo test --workspace` passes; the number of tests is the same as before, but for the changed guard tests.
- [ ] Every feature combination of both crates builds without warnings, with and without `--cfg iotgt_compio`; `iotgt-io` builds on Rust 1.88 without the cfg.
- [ ] `iotgt-io`'s `Cargo.toml` names no crate of this project, and `cargo publish --dry-run -p iotgt-io` passes.
- [ ] No `iotgt::uring` path is left in the repository.
- [ ] `testing/tlc.sh` and `scripts/verus.sh` pass.
- [ ] A call of `recv_advance` or `recv_done` without `unsafe` does not compile (doc test).
- [ ] `tests/layering.rs` fails if `engine`, `cpus` or `control` names `iotgt_io`.
- [ ] One 512-byte read is within 2% of `main`, at queue depth 1 and 32.
- [ ] `iotgt-nvme` builds against the branch once its paths are changed (checked with a path patch, not committed there).

## Not in this change

- Any clean-up or renaming of `iotgt-io`'s API, or a public `RecvMulti`.
- Publishing either crate.
- macOS, FreeBSD or Windows.
- The `iotgt-nvme` pull request that moves its 32 `iotgt::uring` paths and its pinned revision; it follows in that repository.

## Notes

Follows #80 and #82, which gave `uring` its request layer, second driver and public `submit`.
