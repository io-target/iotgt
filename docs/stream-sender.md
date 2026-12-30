# StreamSender: the gather-send harness for stream transports

`StreamSender` (`src/stream/mod.rs`) is the send path of a stream
transport (a transport over a byte stream, such as TCP). This guide
explains how it works, for a reader who is new to the code.

What it does:

- It takes finished work from a queue.
- It packs many items into one vectored send, and ships it.
- In zero-copy mode it also holds back slot reuse until the kernel no
  longer references the pages.

It knows no protocol. The transport gives it one closure that stages
one work item.

| Related | Where |
|---------|-------|
| The receive side | [`StreamReader`](stream-reader.md) |
| Threads, reactor, slots | [`architecture.md`](architecture.md) |
| The only user today: `iotgt-nvme`'s TCP transport | that repository's [`docs/nvme-tcp.md`](https://github.com/io-target/iotgt-nvme/blob/main/docs/nvme-tcp.md) |

Other stream protocols (iSCSI, NBD) would use it the same way.

## Index

- [Start here](#start-here)
  - [Words used in this guide](#words-used-in-this-guide)
  - [One turn of the sender](#one-turn-of-the-sender)
- [1. Why a separate harness](#1-why-a-separate-harness)
- [2. Layering](#2-layering)
- [3. Data structures](#3-data-structures)
  - [3.1 `GatherBatch` (`iotgt-io/src/sendbatch.rs`)](#31-gatherbatch-iotgt-iosrcsendbatchrs)
  - [3.2 Send ops (`iotgt-io/src/ops.rs`)](#32-send-ops-iotgt-iosrcopsrs)
  - [3.3 `GatherSendBatch` (private)](#33-gathersendbatch-private)
  - [3.4 `Staged`: the transport's verdict](#34-staged-the-transports-verdict)
  - [3.5 `StreamSender` and `ZcStats`](#35-streamsender-and-zcstats)
  - [3.6 Constructor](#36-constructor)
  - [3.7 What the harness touches in `iotgt::engine`](#37-what-the-harness-touches-in-iotgtengine)
- [4. The send loop](#4-the-send-loop)
  - [4.1 `run()`](#41-run)
  - [4.2 One turn of `send_batches()`](#42-one-turn-of-send_batches)
- [5. Staging one batch](#5-staging-one-batch)
- [6. Shipping: one op, short-send loop, fallbacks](#6-shipping-one-op-short-send-loop-fallbacks)
- [7. The zero-copy lifecycle](#7-the-zero-copy-lifecycle)
  - [7.1 Tag release](#71-tag-release)
  - [7.2 Double buffer](#72-double-buffer)
  - [7.3 Anti-deadlock: `next_work_reaping()`](#73-anti-deadlock-next_work_reaping)
- [8. Teardown](#8-teardown)
- [9. Invariants](#9-invariants)

## Start here

### Words used in this guide

| Word | Meaning |
|------|---------|
| Work item (`W`) | one thing to send: a response, or a request for data. The transport defines it |
| Staging | turning one work item into bytes to send: headers written to the arena, payload referenced in place |
| Batch | all the items that go out in one send |
| Gather send | one `sendmsg` over a list of memory pieces (iovecs) |
| iovec | one (pointer, length) piece of a gather send |
| Arena | a small preallocated buffer for headers and digests |
| Zero-copy (ZC) send | the kernel sends straight from our pages instead of copying them |
| Notification ("notif") | the second completion of a ZC send: the kernel has dropped its page references |
| Short send | the kernel accepted only part of the bytes |
| Slot, tag | see [`architecture.md`](architecture.md) |

### One turn of the sender

```mermaid
---
config:
  layout: dagre
---
flowchart LR
    w["wait for one<br/>work item"] --> s["stage it and every<br/>other ready item<br/>into one batch"]
    s --> c{"zero-copy on, and<br/>payload large enough?"}
    c -- yes --> z["zero-copy send<br/>(SENDMSG_ZC, or fixed-buffer SEND_ZC)"]
    c -- no --> p["SENDMSG (copy)"]
    z --> r["release tags that need<br/>no notification"]
    p --> r
    r --> w
    z -. "later: notification" .-> n["release the tags whose<br/>payload was sent in place"]
```

## 1. Why a separate harness

A simple send path does one `write` per message. On a busy 100G link
that causes three problems:

| Problem | What `StreamSender` does |
|---|---|
| One syscall (and reactor park) per small message | Gathers many messages into one `sendmsg` |
| One payload copy into the kernel | References slot payloads in place; optional `SENDMSG_ZC` |
| Two send SQEs on one socket have no order guarantee | Exactly one send op in flight per connection; short sends resume on the same batch |

The pieces that solve this (header arena, iovec gather, ZC with copy
fallback, short-send resume, notification reaping, double buffering)
are not protocol-specific, so they live in their own module.

## 2. Layering

```mermaid
---
config:
  layout: dagre
---
flowchart TB
    t["transport<br/>message encode + staging closure"] --> s["iotgt::stream<br/>StreamSender: batching, ordering, ZC policy"]
    s --> e["iotgt::engine (no IO)<br/>SlotArray&lt;C&gt;, SendList&lt;W&gt;, BufPool"]
    s --> u["iotgt_io (no protocol)<br/>GatherBatch, ops::sendmsg*,<br/>send_zc_vec_fixed_raw, SendZcOp, ZcNotif"]
```

Per connection, three kinds of task share one queue's slot engine and
send list. They never call each other.

```mermaid
---
config:
  layout: dagre
---
flowchart LR
    recv["recv loop"] -- "claim_tag / submit" --> q
    slot["slot tasks"] -- "push W" --> q
    q["Queue core + send list<br/>(one thread, no locks)<br/>SlotArray&lt;C&gt;: slots + tags<br/>SendList&lt;W&gt;: FIFO"] -- "work.next()" --> send["send loop:<br/>StreamSender"]
    send --> sock["socket"]
```

The slot engine and the send list are owned by an
`iotgt::queue::Queue`. The recv and send paths reach them through the
transport's own type.

Slot tasks (and a recv path that must ask the host for data) push `W`.
The send loop pulls it. That is the only coupling.

## 3. Data structures

```text
  StreamSender                                   [iotgt::stream]
    batches: [GatherSendBatch; 2]
       gather: GatherBatch  ------------------>  [iotgt_io]
       tags_at_cqe, tags_at_notif: Vec<u16>
       pending_notifs: Vec<ZcNotif>  --------->  [iotgt_io]
    inflight: VecDeque<usize>    (<= 2)
    vec_fixed_ok, zc_min_avg, zc_* counters

  run() borrows, for its whole duration:
    &SlotArray<C>   release_tag()                [iotgt::engine]
    &SendList<W>    next / try_next / poll_next  [iotgt::engine]
```

The sender owns its batches. It only borrows the slots and the work
list.

### 3.1 `GatherBatch` (`iotgt-io/src/sendbatch.rs`)

Pure byte/pointer plumbing: a header arena, an iovec list, and a
short-send cursor. No tags, no async.

| Field | Meaning |
|---|---|
| `arena_ptr`, `arena_len` | Header arena. Heap-owned (`_arena_owner`), or borrowed from the registered data pool |
| `buf_index: Option<u16>` | Fixed-buffer index of the pool arena. `Some` enables the vectored fixed-buffer ZC send |
| `arena_used` | Bytes used in the arena |
| `iovs`, `iov_cap` | Gather list and its hard cap (clamped to `UIO_MAXIOV` = 1024) |
| `live` | First iovec not yet fully sent |
| `msghdr` | `sendmsg` descriptor, pointed at `iovs[live..]` before each submit |
| `payload_bytes`, `payload_items` | Payload totals this round (headers excluded) |

| Method | Does |
|---|---|
| `new(arena_bytes, iov_cap)` | Heap arena (at least 4 KiB) |
| `from_pool_arena(ptr, len, buf_index, iov_cap)` | `unsafe`: arena borrowed from the registered pool |
| `arena_tail()` / `push_arena(n)` | Encode a header at the tail, then publish `n` bytes as an iovec; panics if `n` is larger than the tail |
| `push_raw(ptr, n)` | `unsafe`: add a payload reference in place; the bytes must stay valid until the batch's send and its notifications complete. Merges with the previous iovec if byte-contiguous |
| `note_payload(bytes)` | Count one payload item (feeds `avg_payload`) |
| `payload_bytes()`, `avg_payload()` | Totals for the copy/ZC choice and the gather cap |
| `fits(arena_need, iovs_need)` | Room for one more worst-case item? |
| `msghdr()` / `live_iov()` | Unsent suffix, as a `msghdr` or as `(iov ptr, count)` |
| `advance(n)` | Consume `n` sent bytes; `true` when all sent |
| `reset()` | Recycle for the next round |

Because `push_raw` merges contiguous chunks, a batch of only headers
(for example many data solicitations) becomes a single iovec.

### 3.2 Send ops (`iotgt-io/src/ops.rs`)

| Function | Opcode | Returns | CQEs |
|---|---|---|---|
| `sendmsg_raw(fd, msghdr)` | `SENDMSG` | `RawOp` -> `io::Result<u32>` | 1 |
| `sendmsg_zc_raw(fd, msghdr)` | `SENDMSG_ZC` | `SendZcOp` | 2 |
| `send_zc_vec_fixed_raw(fd, iov, n, buf_index)` | `SEND_ZC` + `VECTORIZED` + fixed buf | `SendZcOp` | 2 |

All are `unsafe`: the memory must stay valid until the terminal CQE.
Both ZC ops request `REPORT_USAGE`.

```text
  SendZcOp
    |-- CQE 1: op.sent().await  -> bytes accepted (like sendmsg)
    '-- CQE 2: op.into_notif()  -> ZcNotif future, yields `copied: bool`
               fires when the kernel drops its last page reference.
               Until then the arena and slot buffers MUST NOT be reused.
```

Always take `into_notif()`, even when `sent()` fails. A failed ZC send
can still pin pages (`F_MORE`). If it pinned nothing, the notif future
resolves at once. `copied == true` means the kernel copied after all
(always true on loopback).

### 3.3 `GatherSendBatch` (private)

One `GatherBatch` plus the tag bookkeeping:

| Field | Meaning |
|---|---|
| `gather` | The `GatherBatch` |
| `arena_per_item`, `iovs_per_item` | Transport's worst-case sizes, for `fits()` |
| `tags_at_cqe` | Tags to release when the send completes |
| `tags_at_notif` | Tags to release after all notifs are reaped |
| `pending_notifs` | One `ZcNotif` per ZC op issued. More than one only after short sends (capacity 8) |

Sizing per batch, from `sqsize = n`: arena `n * arena_per_item`; iovec
cap `n * iovs_per_item + iovs_per_item` (then clamped to 1024); each
tag vector `n`.

### 3.4 `Staged`: the transport's verdict

The staging closure returns one value per item. This is the whole
protocol contract:

| Variant | Meaning | Where the tag goes |
|---|---|---|
| `NoRelease` | No tag to free (a data solicitation: the slot stays `Receiving`) | nowhere |
| `AtCqe(tag)` | Op references no slot memory (header/status only) | `tags_at_cqe` |
| `AtNotif(tag)` | Op references slot buffers in place | `tags_at_notif` |

### 3.5 `StreamSender` and `ZcStats`

| Field | Meaning |
|---|---|
| `batches: [GatherSendBatch; 2]` | Double buffer: stage one while the other waits for notifs |
| `inflight: VecDeque<usize>` | Batches waiting for notifs, oldest first (at most 2) |
| `vec_fixed_ok` | Use the vectored fixed-buffer ZC op. Starts `true` when a pool arena was given |
| `zc_min_avg` | Minimum average payload per item for a batch to use ZC |
| `zc_batches`, `zc_copied`, `zc_fallbacks` | Counters, returned by `stats()` as `ZcStats` |

| `ZcStats` field | Counts |
|---|---|
| `zc_batches` | Batches retired with at least one notif outstanding |
| `zc_copied` | Notifs that reported the kernel copied anyway |
| `zc_fallbacks` | ZC sends refused with `ENOMEM`/`ENOBUFS` and sent by copy |

High `zc_copied` or `zc_fallbacks` means ZC is not paying off.

Public constants:

| Name | Value | Meaning |
|---|---|---|
| `DEFAULT_ZC_MIN_BYTES` | 12288 | Default `zc_min_avg`. Measured copy/ZC crossover; depends on NIC and IOMMU |
| `ZC_GATHER_CAP` (private) | 1 MiB | Stop gathering a ZC-bound batch at this much payload |

### 3.6 Constructor

```rust
pub unsafe fn new(
    sqsize: u16,
    arena_per_item: usize,
    iovs_per_item: usize,
    pool_arena: Option<(*mut u8, u16)>,  // (ptr, buf_index)
    zc_min_avg: usize,
) -> StreamSender
```

- `pool_arena = Some((ptr, idx))`: a registered region of at least
  `2 * sqsize * arena_per_item` bytes, from
  `BufPool::reserve_arena`. Batch 0 takes the first half, batch 1 the
  second. Arena and payloads then share one `buf_index`, so a batch
  can ship with `send_zc_vec_fixed_raw`: no per-send page pin or IOMMU
  map.
- `None`: heap arenas; ZC uses plain `SENDMSG_ZC`.
- Safety: `ptr` must cover that size and stay alive and unaliased for
  the sender's whole life. Nothing can check this.

### 3.7 What the harness touches in `iotgt::engine`

| Type | Role for the sender |
|---|---|
| `SendList<W>` | FIFO of work. `push` rings the send-loop waker. `try_next` (no wait), `poll_next`, `next`. After `close()`, queued work comes out first, then `None` |
| `SlotArray<C>` | Slots, LIFO tag freelist, data pool. `release_tag(tag)` is the sender's only write: `Responding -> Free`, drops the slot's data lease back to the pool, wakes a recv path parked in `await_tag` |
| `Slot<C>` | `data: RefCell<SlotData>`: a pool lease (one or more page segments), an owned fallback buffer, or (recv ring) a ring region. The sender reads read-payload segments from it |

Slot lifecycle. The sender acts only at the end (`release_tag`):

```mermaid
---
config:
  layout: dagre
---
stateDiagram-v2
    Free --> Receiving: claim_tag
    Receiving --> Receiving: solicit data
    Receiving --> Ready: submit
    Ready --> Executing: await_command
    Executing --> Responding: begin_respond
    Receiving --> Responding: respond_receiving (e.g. payload digest error)
    Responding --> Free: release_tag (send path)
```

## 4. The send loop

### 4.1 `run()`

```rust
pub async fn run<C: Copy, W, F>(
    &mut self, fd: &SharedFd, send_zc: bool,
    slots: &SlotArray<C>, work: &SendList<W>, mut stage: F,
) -> io::Result<()>
where F: FnMut(&mut GatherBatch, &W) -> Staged
```

`run()` does three things:

1. It calls `send_batches()`.
2. It **always** calls `drain()`.
3. It returns the result of step 1.

Every exit (close, send error, `WriteZero`) drains, because the caller
frees the arena and slot memory right after the send task ends.

### 4.2 One turn of `send_batches()`

```text
  +-> 1. first item  = carry, else next_work_reaping()   (7.3)
  |   2. idx         = acquire()  free batch; reap oldest if both busy
  |   3. carry       = stage_batch(first + every ready item)    (5)
  |   4. use_zc      = send_zc && avg_payload() >= zc_min_avg
  |      ship_batch(use_zc)  one op; loop only on short send   (6)
  |   5. retire(idx) release AtCqe tags; queue ZC batch          (7)
  '----------------------------------------------------------------
```

- **How the loop ends.** `next_work_reaping()` returning `None` (list
  closed) ends it with `Ok`. An error from `ship_batch` ends it with
  that error.
- **`carry`** holds an item that did not fit. It starts the next round.
  It is never pushed back to the list.
- **The copy or ZC choice is per batch**, because the batch is one send.
  The signal is the average payload per item. A steady workload is all
  small or all large, and ZC only wins when the payload outweighs the
  cost of pinning and IOMMU mapping.

## 5. Staging one batch

```text
  stage_batch(batch, first, work, stage, cap):
    item = first
    loop:
      if !batch.fits()         -> return Some(item)  (carry)
      match stage(&mut gather, &item):
        NoRelease    -> -
        AtCqe(t)     -> tags_at_cqe.push(t)
        AtNotif(t)   -> tags_at_notif.push(t)
      if cap is Some(zc_min)
         && avg_payload >= zc_min
         && payload_bytes >= ZC_GATHER_CAP  -> return None
      item = work.try_next()   (none left -> return None)
```

| Rule | Why |
|---|---|
| `fits()` uses the worst-case item size, before staging | Staging can never overrun the arena or the iovec cap |
| `cap = Some(zc_min_avg)` only when `send_zc` is on | Only ZC batches pin pages; copy batches gather freely |
| Cap at 1 MiB of payload | Bounds pinned pages per send, first-byte latency, and one connection's share of the memlock budget |
| The first item always stages | A single item larger than the cap still makes progress |

One read response with a data header, payload, data digest and status
message, in the batch:

```text
  arena:  [ data hdr | digest | status ]
  iovecs:  1 -> data hdr               (arena)
           2 -> slot payload seg 0     (in place, no copy)
           .. -> more payload segs     (if the lease is scattered)
           3 -> digest                 (arena)
           4 -> status                 (arena)
```

The digest and the status are next to each other in the arena, so
`push_raw` merges them into one iovec. Only headers and digests are
written to the arena. Payload bytes do not move.

## 6. Shipping: one op, short-send loop, fallbacks

`ship_batch(fd, batch, zc, &mut zc_fallbacks, &mut vec_fixed_ok)`:

```text
  loop:
    if use_zc:
      fixed = batch.buf_index() if vec_fixed_ok
      op = fixed ? send_zc_vec_fixed_raw(live_iov, idx)
                 : sendmsg_zc_raw(msghdr)
      res = op.sent().await
      pending_notifs.push(op.into_notif())     <- BEFORE checking res
      on error: see table
    else:
      n = sendmsg_raw(msghdr).await?
    if n == 0             -> Err(WriteZero)
    if gather.advance(n)  -> Ok   (all sent)
    else                  -> loop: re-issue unsent suffix, same batch
```

| Result | Action |
|---|---|
| `Ok(n)`, all sent | Done |
| `Ok(n)`, short | `advance(n)` skips sent iovecs and trims the partial one in place. Re-issue on the same batch, still ZC if it was ZC. This adds another notif |
| `Ok(0)` | `Err(WriteZero)` |
| `EINVAL`/`EFAULT`/`EOPNOTSUPP` on the fixed op | Kernel lacks `IORING_SEND_VECTORIZED`. Set `vec_fixed_ok = false` for the rest of the connection; retry as plain `SENDMSG_ZC` |
| `ENOMEM`/`ENOBUFS` on a ZC op | Memlock (`RLIMIT_MEMLOCK`) budget hit; it is shared across connections. `zc_fallbacks += 1`; send the rest of this batch by copy. Not a connection error |
| Any other error | Return it (run() still drains) |

- **Why push the notif first.** A failed ZC send may still hold pinned
  pages. Only a stashed handle makes `drain()` wait for them.
- **ZC is an optimization.** No correctness depends on it.

## 7. The zero-copy lifecycle

With ZC, the kernel holds the slot pages until the peer ACKs the data.
Reusing a slot before that corrupts data on the wire. So payload tags
wait for the notification, and the loop must never deadlock waiting.

### 7.1 Tag release

| Class | Released in | When |
|---|---|---|
| `AtCqe` | `retire()` | Right after the send completes |
| `AtNotif` | `recycle()` | After every notif of the batch is reaped |
| `NoRelease` | - | - |

| Function | Does |
|---|---|
| `retire(idx)` | Release all `tags_at_cqe`. No pending notifs (the batch was sent by copy from the start): `recycle()` now. Otherwise `zc_batches += 1` and push `idx` on `inflight`. A batch whose ZC attempt fell back still holds that attempt's notif, which resolves at once, so it takes this path too |
| `reap(idx)` | Await each notif (count `copied` in `zc_copied`), then `recycle()` |
| `recycle()` | Release `tags_at_notif` and `reset()` the batch |

### 7.2 Double buffer

```text
  time ------------------------------------------------------------>
  batch A: [stage][ship] ....wait notifs (~1 RTT).... [reap]
  batch B:              [stage][ship] ....wait notifs.... [reap]
                         ^ B works while A waits.
                           Sends never overlap: wire order is kept.
```

`acquire()`: if both batches are in `inflight`, `reap_oldest()` first.
Then return the batch not in `inflight`.

### 7.3 Anti-deadlock: `next_work_reaping()`

The trap: all tags are notif-gated and the host is idle. No new work
arrives, and only a notif can free a tag. Waiting only for work would
hang.

```text
  inflight empty?  -> work.next().await
  else poll both, in one poll_fn:
     work.poll_next()                  -> Ready(item): return it
     poll_notifs(oldest batch notifs)  -> all done: pop it from
                                          inflight, recycle(), loop
```

`poll_notifs` polls each notif once and removes finished ones. It never
drops an unfinished future. Rule: **tag release never depends on new
work arriving.**

## 8. Teardown

Driven by `Queue::shutdown` (`src/queue/teardown.rs`),
which the transport's `run_queue` calls with the socket and the
permit:

| Step | Action | Effect |
|------|--------|--------|
| 1 | the recv loop ends (EOF, error, or protocol termination) | teardown starts |
| 2 | close the buffer pool (`BufPool::close()`) | reads parked on a full pool give up (the frontend fails them; `iotgt-nvme`: `ABORT_QUEUE`). The pages they wait for are held by responses this sender may never send |
| 3 | quiesce | wait until no slot is executing |
| 4 | `send.close()` (`SendList::close()`), then unwedge: `shutdown(fd)` | a FIN follows what is already queued; a send parked on a full socket fails |
| 5 | `send_batches()` returns | `None` from the work list, or a send error |
| 6 | `run()` calls `drain()` | reap every batch on `inflight`; then reap both batches again. The second pass covers a batch that a send error left mid-ship: it is not on `inflight`, but may hold notifs |
| 7 | wait for the send task to finish and, once more, until no slot is executing | see the outcomes below |

Outcomes of step 7:

| Outcome | Action |
|---------|--------|
| Send task still running after the grace (a tenth of the teardown budget: 1 s by default) | `connect(fd, AF_UNSPEC)`: a TCP abort, the fd stays open. RST; the write and retransmit queues are purged. Socket buffers (skbs) the host never acked are freed, so their ZC notifs fire. Keep waiting for the rest of the budget. Not done for a slot that is still executing |
| Finished (the send task returned, no slot executing) | the queue memory can be freed, then the socket closed |
| Timeout, or the send task panicked | leak the queue, tasks, socket and permit. Never free memory the kernel may still touch |

**The abort is what bounds the notification drain.**

- A notif fires only once the kernel frees the last socket buffer (skb)
  that holds the batch's pages.
- Data a host never acked (it stopped reading, or is unreachable) stays
  in the write queue after `shutdown(SHUT_RDWR)`. The drain would then
  outlast the teardown budget and leak the connection.
- An in-kernel target gets the same abort from `sock_no_linger()` on
  release. `SO_LINGER` acts only on close, and here the fd must stay
  open until the send task has finished.

`Drop for StreamSender` has a `debug_assert!` tripwire: `inflight`
must be empty and no batch may hold notifs. A trip means some path
shipped ZC ops without draining, which is a use-after-free risk.

## 9. Invariants

1. **No steady-state allocation.** Arenas, iovec lists, tag vectors,
   and notif vectors are allocated in `new()`. The loop only resets.
   The notif vector can grow only after more than 8 short sends in one
   batch.
2. **No locks, no atomics.** One thread. `SendList` and `SlotArray`
   use `Cell`/`RefCell` and wakers.
3. **One send op in flight per connection.** Double buffering overlaps
   waits, not sends. (The queue thread's single `io_uring_enter` still
   submits this send together with other connections' SQEs; see
   [`architecture.md`](architecture.md) §4.)
4. **ZC gating.** A tag whose payload is in a batch's iovecs is freed
   only after all of that batch's notifs are reaped.
5. **Drain on every exit.** `run()` drains before returning; the
   `Drop` tripwire checks it.
6. **No deadlock.** Tag release never waits for new work.

A transport supplies its own staging closure and its worst-case
per-item sizes (`arena_per_item`, `iovs_per_item`). That is all the
protocol knowledge in the send path.
