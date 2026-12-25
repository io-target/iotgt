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
`uring`, `stream`, `rdma` and `backend` rather than the per-tag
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
8. **`uring::ops::send` has no send-all.** A frontend that does not use
   `StreamSender` writes its own short-send resume loop.
9. **`GET_STATS` does not say whether a thread's pool is up.** The
   torn-down state is recognisable only as `fixed_bufs_free: null` with
   an empty `queues` list. Want: an explicit per-thread flag.

Not friction: in-order replies are a property of the blk test
protocol. NBD echoes cookies and needs no reorder step.

## 4. Where this came from

This crate was cut from
[`io-target/ioutgt`](https://github.com/io-target/ioutgt) at commit
`7af70af0df34`, where it was the `ioutgt` package, and renamed `iotgt`.
That repository is archived and holds the earlier history; the NVMe
target from the same repository continues as
[`iotgt-nvme`](https://github.com/io-target/iotgt-nvme).
