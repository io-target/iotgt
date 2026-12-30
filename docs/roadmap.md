# Roadmap

What comes next for the `iotgt` library, by area. Work on the NVMe
target built on it (performance, benchmarks against kernel nvmet, the
NVMe protocol backlog) is tracked in the
[`iotgt-nvme`](https://github.com/io-target/iotgt-nvme) repository.

## 1. New transports

The transport contract ([`architecture.md`](architecture.md) §5) and the
shared `iotgt::harness` make a transport a set of six pieces on its own
`SlotArray<C>` + `SendList<W>`. `iotgt-nvme::tcp` and
`iotgt-nvme::rdma` are the templates.

NBD is no longer the planned next frontend, and iSCSI may come later. A
ceph-osd style consumer is a possible next user; it would reuse mainly
`iotgt-io`, `stream`, `rdma` and `backend` rather than the per-tag
`queue`/`harness` shape.

| Transport | Status |
|-----------|--------|
| NVMe/RDMA (`iotgt-nvme::rdma`) | done (M15–M17) |
| NBD (`iotgt-nbd`) | not planned next. Simple wire protocol; the 64-bit cookie lives in the slot like the CID. Not NVMe-shaped (mapping: [`architecture.md`](architecture.md) §5.1) |
| iSCSI (`iotgt-iscsi`) | maybe later. Largest surface (login, task management, R2T-like Data-Out); slots map via ITT |

## 2. Operational

| Item | Status |
|------|--------|
| CI (fmt, clippy, MSRV, `iotgt` without rdma-core, tests, TLA+ models, `cargo publish --dry-run`, Verus proofs) | done: [`.github/workflows/ci.yml`](../.github/workflows/ci.yml) (seven jobs) |
| Prometheus text endpoint on the control socket (reuse the per-thread stats JSON) | open |

## 3. Library API before the next frontend

Writing the test-only block frontend
([`tests/blk_common/mod.rs`](../tests/blk_common/mod.rs)) against the
library showed where a second real frontend would have to repeat or
work around something. None of it blocks the NVMe target. Items 1, 2
and 4 are worth doing before the next frontend starts.

1. **The queue takes its resources only at `shutdown`.**
   `Queue::shutdown(self, unwedge, resources)` is the first time the
   queue sees the fd and connection permit. Between `start` and
   `shutdown` each transport guards them itself, so a panic does not
   close an fd number that leaked tasks still use, and counts the leak
   itself on `Teardown::Leaked`. `iotgt-nvme` hand-rolls
   `ConnResources`
   ([`src/tcp/connection.rs`](https://github.com/io-target/iotgt-nvme/blob/main/src/tcp/connection.rs));
   the blk frontend hand-rolls `Held`. Want: the queue takes the
   resources at `start` (or `install`) and owns the whole
   free/leak/count decision.
2. **Intake cannot be stopped except by poisoning.**
   `SlotArray::await_tag` wakes only on `release_tag` or `poison`. When
   the send path dies holding tags, a recv loop parked on tag
   exhaustion sleeps forever; the blk frontend forges a `Violation` to
   wake it. Want: `SlotArray::close_intake()` so `await_tag` returns
   `None`, or a "sender ended" signal from `Queue`.
   **Possible hang in NVMe/TCP, unverified:** its recv loop also parks
   in `await_tag`
   ([`src/tcp/recv.rs`](https://github.com/io-target/iotgt-nvme/blob/main/src/tcp/recv.rs)),
   and `send_task` only calls `shutdown(fd)` on a send error
   ([`src/tcp/connection.rs`](https://github.com/io-target/iotgt-nvme/blob/main/src/tcp/connection.rs)),
   which does not wake `await_tag`. A connection whose send path fails while intake
   waits on a full tag set might never tear down. Write a targeted test
   (tag set exhausted, then fail the sender) before changing code.
3. **TCP teardown pieces are per transport.** `close_on_poison`,
   `unwedge`, `wait_flushed` and `abort_connection` live in
   `iotgt-nvme`'s
   [`src/tcp/connection.rs`](https://github.com/io-target/iotgt-nvme/blob/main/src/tcp/connection.rs);
   every TCP frontend needs the same set. Want: an `iotgt::stream`-level
   helper for a raw fd giving the unwedge steps, the poison hook and the
   flush wait.
4. **Slot lease to backend needs a `RefCell` guard across an await,
   plus `unsafe`.** `Slot::data()` returns a `RefMut`, and
   `Backend::read_segs` / `write_segs` are `unsafe`, so every frontend
   carries `#[allow(clippy::await_holding_refcell_ref)]` and repeats a
   SAFETY argument that the slot's `Executing` state already
   guarantees. Want: safe `read_into_slot` / `write_from_slot` on the
   queue that check the state and own the borrow.
5. **`StreamReader` has no exact-length read.** Each stream frontend
   writes its own `fill`/`consume` loop for fixed headers and for
   payloads into a slot. Want: `StreamReader::read_exact(&mut [u8])`
   and a safe read into a slot lease.
6. **No no-op event link.** A transport with `Event = ()` still boxes
   two closures for `CtrlLink`. Want: `CtrlLink::none()` or
   `ConnHandles::stats_only(stats)`.
7. **TCP accept boilerplate.** `bind`/`accept`/`peer` and the
   `into_std()` to `OwnedFd` hand-off are identical in `iotgt-nvme`'s
   [`src/tcp/transport.rs`](https://github.com/io-target/iotgt-nvme/blob/main/src/tcp/transport.rs)
   and the blk frontend. Want: a small `harness` helper.
8. **`iotgt_io::ops::send` has no send-all.** A frontend that does not use
   `StreamSender` writes its own short-send resume loop.
9. **`GET_STATS` does not say whether a thread's pool is up.** The
   torn-down state is recognisable only as `fixed_bufs_free: null` with
   an empty `queues` list. Want: an explicit per-thread flag.

Not friction: in-order replies are a property of the blk test
protocol. NBD echoes cookies and needs no reorder step.

## 4. Formal verification

What is proven and modelled today is in
[`architecture.md`](architecture.md) §1.1 and §11.1. These are the next
targets, in order. The plan and its decisions are in
[#49](https://github.com/io-target/iotgt/issues/49).

The order follows one rule: arithmetic that reaches `unsafe` first, then
state machines whose bugs span several calls; of two that rank the same,
the cheaper one first. Targets 1 and 8 stand outside that rule: each
makes a module **proved whole**. In such a module every function has a
Verus contract, a marker that names the TLA+ model which covers it, or a
`// TRUSTED: <why>` comment, and `scripts/verus.sh` checks that. A model
marker counts only for a model with trace replay.

| # | Target | Tool | What it is to state | Stays trusted | Status |
|---|--------|------|---------------------|---------------|--------|
| 1 | `cpus` proved whole, and the gate that checks it | Verus | no panic and no overflow in every function Verus can read; for `set`, `clear` and `test` also which CPUs are in the set, if that can be said with `CpuSet::words` private | what parses text or calls the OS: `from_cpulist`, `topology.rs`, `thread.rs` | [#58](https://github.com/io-target/iotgt/issues/58) |
| 2 | `iotgt-io/src/sendbatch.rs`: `fits`, `arena_tail`, `push_arena`, `advance_iovecs` | Verus | the bytes used never exceed the arena; the walk over a short send stays inside each iovec entry | `libc::iovec`, the pointer step | open; see [#59](https://github.com/io-target/iotgt/issues/59) |
| 3 | `rdma/wr.rs`: `fill_sges`, `post_sge_runs` | Verus | each length fits its segment, the lengths sum to the request, and the remote address does not wrap | `ibv_sge` | open. No test runs these two |
| 4 | `iotgt-io/src/bufring.rs`: the buffer offset, the ring slot index, the size of a buffer | Verus | offset and index stay in range, and the size fits its `u32` | the pointer step | open; see [#60](https://github.com/io-target/iotgt/issues/60) |
| 5 | `stream`: what is left of a chunk in `fill_bid`, the arena split in `StreamSender::new`; the resume loop of `read_direct_vectored` shares its walk with target 2 | Verus | offsets stay inside the chunk and the arena | the length the kernel reports | open |
| 6 | Trace replay for `src/queue/Teardown.model`, from a new recording test at the model's size | TLA+ | a recorded teardown is a behaviour of the model, and a falsified one is refused | - | open |
| 7 | A model of the buffer ring, with replay from its unit tests | TLA+ | no buffer goes back to the kernel while a write still reads it, and no wait for a buffer misses its wake-up | the kernel's side of the ring | open |
| 8 | `engine` proved whole | Verus, model markers | every function has one of the three; the slot methods take markers, not a Verus contract on the transitions | to be sketched once 1 and 6 are done | open; waits for 1 and 6 |
| 9 | A model of the mailbox | TLA+ | no message is left while the receiver sleeps | the eventfd | open; see [#61](https://github.com/io-target/iotgt/issues/61) |
| 10 | A model of the RDMA CM listener | TLA+ | no event is taken and then lost, and no id is destroyed with an event unacked | librdmacm; its traces need an rxe device | open |

Rules for all of them:

- Code behind a `Cell` or `RefCell` is proven the way the pool was: the
  logic moves into a plain function that the method calls. Facts that
  hold from one call to the next are for a TLA+ model. The cell types of
  `vstd` are not used: they would make `vstd` a dependency of every
  build.
- A target may move shipped code, but not make it slower: only into a
  function the compiler can inline, with no new allocation, lock, atomic
  or branch on the IO path. A change to a data structure or a loop needs
  a measured fio run in `iotgt-nvme` before and after. `cpus` is not on
  the IO path.
- Not targets: `rdma/stats.rs`, and `fixed.rs` and `ops.rs` of
  `iotgt-io`. None has arithmetic that reaches `unsafe`.

What each target would cost, with sources, is in
[`docs/research/verification-targets.md`](https://github.com/io-target/iotgt/blob/research/verification-targets/docs/research/verification-targets.md)
on the branch `research/verification-targets`. The fourth column is a
sketch from reading the code: no contract of targets 2 to 10 was tried
in Verus yet. Known risks for target 1: a `for` over `CpuSet::iter`
fails in Verus for a reason not yet found, and the route to a contract
over the private field is untried.

## 5. Where this came from

This crate was cut from
[`io-target/ioutgt`](https://github.com/io-target/ioutgt) at commit
`7af70af0df34`, where it was the `ioutgt` package, and renamed `iotgt`.
That repository is archived and holds the earlier history; the NVMe
target from the same repository continues as
[`iotgt-nvme`](https://github.com/io-target/iotgt-nvme).
