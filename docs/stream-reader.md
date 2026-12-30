# StreamReader: the recv byte source for stream transports

`StreamReader` (`src/stream/reader.rs`) is the byte plumbing of a
stream transport's receive path. This guide explains how it works, for
a reader who is new to the code.

What it does:

- It holds the socket fd and issues the receive operations.
- It hands the transport a window of received bytes.
- For large payloads it can receive straight into caller memory.

It knows no protocol and no slots. It deals only in byte windows and
caller-supplied iovecs. Framing, header decode, digests, payload
reassembly and dispatch stay in the transport.

| Related | Where |
|---------|-------|
| The send side | [`StreamSender`](stream-sender.md) |
| Threads, reactor, slots | [`architecture.md`](architecture.md) |
| The only user today: `iotgt-nvme`'s TCP transport | that repository's [`docs/nvme-tcp.md`](https://github.com/io-target/iotgt-nvme/blob/main/docs/nvme-tcp.md) |

## Index

- [Start here](#start-here)
  - [Words used in this guide](#words-used-in-this-guide)
  - [The two ways bytes reach the transport](#the-two-ways-bytes-reach-the-transport)
- [1. Why it is an object, not a closure](#1-why-it-is-an-object-not-a-closure)
- [2. Two backing modes](#2-two-backing-modes)
- [3. Classic mode](#3-classic-mode)
  - [3.1 `fill` / `consume`](#31-fill--consume)
  - [3.2 `read_direct_vectored`: large tail into the slot](#32-read_direct_vectored-large-tail-into-the-slot)
  - [3.3 Safety and cancellation](#33-safety-and-cancellation)
- [4. Ring mode](#4-ring-mode)
  - [4.1 The ring (`iotgt-io/src/bufring.rs`)](#41-the-ring-iotgt-iosrcbufringrs)
  - [4.2 `fill` in ring mode](#42-fill-in-ring-mode)
  - [4.3 Retaining a payload in place (transport side)](#43-retaining-a-payload-in-place-transport-side)
- [5. Invariants](#5-invariants)
- [6. StreamReader vs StreamSender](#6-streamreader-vs-streamsender)

## Start here

### Words used in this guide

| Word | Meaning |
|------|---------|
| Window | the received bytes the transport has not processed yet |
| Scratch buffer | the reader's own receive buffer in classic mode |
| Classic mode | one scratch buffer, one receive per refill |
| Ring mode | the kernel picks the buffer from a ring the connection provides |
| Provided-buffer ring | a set of buffers handed to the kernel in advance (`BufRing`) |
| Sub-buffer, `bid` | one buffer of the ring, and its id |
| Multishot receive | one submitted operation that completes many times |
| Direct tail | the rest of a large payload, received straight into caller memory (typically the slot's segments) |
| iovec | one (pointer, length) piece of a scatter receive |

### The two ways bytes reach the transport

```mermaid
---
config:
  layout: dagre
---
flowchart LR
    sock["socket"] --> r["StreamReader"]
    r -- "fill(): window of bytes" --> t["transport's<br/>recv state machine"]
    t -- "consume(n)" --> r
    t -- "read_direct_vectored(iovecs)" --> r
    r -- "bytes straight into caller memory<br/>(classic mode only)" --> mem["caller memory<br/>(typically slot segments)"]
```

## 1. Why it is an object, not a closure

| Direction | Shape | Who drives the loop |
|-----------|-------|---------------------|
| Send | **push**: drain work, stage, ship | the harness; it calls a staging closure |
| Receive | **pull**: read bytes, decode a header, then branch (payload, digest, ask the host for data, wait for a free tag) | the transport, because those branches are protocol decisions |

So the shared part of the receive path is a byte source that the
transport pulls from.

The reader uses only `iotgt_io` (`ops::recv`, `ops::recvmsg_raw`,
`ops::recv_multi`, `BufRing`). It uses nothing from `iotgt::engine`.
The reader turns the offsets of the ring (section 4.1) into slices, so it
must be the only code that moves them: the two calls that do are `unsafe`.

## 2. Two backing modes

```rust
pub struct StreamReader { fd: SharedFd, mode: Mode }
enum Mode { Classic(ClassicMode), Ring(RingMode) }
```

| | Classic | Ring |
|---|---|---|
| Constructor | `StreamReader::new(fd, cap)` | `StreamReader::new_ring(fd, ring)`, `unsafe` (4.1) |
| Buffer | One scratch `Box<[u8]>` of `cap` bytes | The connection's own `BufRing` (2 sub-buffers) |
| Recv op | One `ops::recv` per refill | One multishot `ops::recv_multi`, re-armed when it ends |
| Large-tail direct path | `read_direct_vectored` | Not allowed |
| Zero-copy write payload | Direct tail only | Payload retained in place in the ring |
| Used when | Default | The transport asks for it (`iotgt-nvme`: `--recv-buf-mb > 0`, IO queues only) and `BufRing::for_connection` succeeds |

Shared API:

| Method | Does |
|---|---|
| `fill()` | Return the unconsumed window; recv first if it is empty. Empty slice = orderly EOF |
| `fill_with_bid()` | Same, plus the ring sub-buffer id (`Some` in ring mode, `None` in classic) |
| `consume(n)` | Mark `n` bytes of the window as processed |
| `is_ring()`, `ring()` | Mode query; the ring handle in ring mode |
| `read_direct_vectored(iovs)` | `unsafe`; classic only (3.2) |

The reader holds a `SharedFd` clone of the socket, and each recv it
issues keeps one more in its slab entry until the terminal CQE. The
socket closes when the last clone goes, so a dropped reader can leave
ops in flight safely.

## 3. Classic mode

### 3.1 `fill` / `consume`

```rust
struct ClassicMode {
    buf: Option<Box<[u8]>>, // None only during the recv await
    filled: usize,          // valid bytes after the last recv
    pos: usize,             // consumed prefix
}
```

```text
  buf: [ consumed | window ............ | unused ......... ]
       0          pos                   filled             cap

  fill():  if pos == filled:
               take buf -> ops::recv(fd, buf).await -> put buf back
               pos = 0; filled = n         (n == 0 -> empty = EOF)
           return buf[pos..filled]
  consume(k): pos += k      (next fill returns the rest, no syscall)
```

- **Why `buf` is an `Option`.** `ops::recv` is an owned-buffer
  operation: the buffer moves into it and comes back on completion.
- **Split messages.** A header or payload split across two receives is
  handled by the transport's own state. The reader just returns the
  next window.

### 3.2 `read_direct_vectored`: large tail into the slot

When a large payload tail has not arrived yet, copying it through the
scratch buffer costs an extra copy. Instead the transport passes
iovecs that point at the slot's data segments:

```rust
pub async unsafe fn read_direct_vectored(
    &mut self,
    iovs: &mut [libc::iovec],
) -> io::Result<u32>   // bytes received; short only on EOF
```

```text
  precondition: classic mode, window empty (debug_assert)
  total = sum(iov_len); done = 0; idx = 0
  while done < total:
      msghdr over iovs[idx..]
      n = recvmsg_raw(fd, msghdr) [MSG_WAITALL] .await?
      if n == 0: break                 <- EOF mid-payload
      done += n
      advance iovs/idx past n bytes    <- resume point
  return done
```

- One scatter `recvmsg` fills all segments, contiguous or scattered.
- `MSG_WAITALL` makes one completion the normal case. The loop only
  resumes a short (non-zero) return at the right place.
- EOF is reported as a short total.
- `iovs` is left advanced past the received bytes.
- The reader computes no digest. The caller does the CRC after the
  segments are full.

### 3.3 Safety and cancellation

| Who | Guarantees |
|---|---|
| `read_direct_vectored` | Awaits each op inline, so no recv is in flight after it returns. If the whole future is dropped mid-await, the reactor's orphan protocol keeps the op's slab entry until the terminal CQE |
| Caller (`# Safety`) | Every iovec buffer is valid and exclusively borrowed for writes until the future resolves. Typically: slot memory, slot state `Receiving`, queue kept alive by the recv task's `Rc` |

The reader keeps no op across calls, so it has no `Drop` tripwire
(unlike `StreamSender`, which keeps ZC notifs between turns).

## 4. Ring mode

### 4.1 The ring (`iotgt-io/src/bufring.rs`)

`BufRing::for_connection(ring_bytes)` builds a provided-buffer ring for
**one** connection. A shared ring is unsafe: a recv CQE gives only
`(bid, len)`, and the running per-buffer offset is tracked in
userspace, so two readers would mix their bytes. One reader could also
hand back a buffer that the other still reads, and the kernel would
overwrite it. The type system cannot rule this out, so
`StreamReader::new_ring` is `unsafe`: the caller promises that nothing
else receives from the ring while the reader lives, or while a receive it
left is in flight. That covers a second reader, and `ops::recv_multi` with
the ring's `bgid`. A ring is not for a later reader either: chunks that the
first one left are not counted, so the bytes would be wrong.

| Property | Value |
|---|---|
| Sub-buffers | Exactly 2 (`NBUFS`), each `ring_bytes / 2` rounded down to a page, at least one page |
| Mode | Incremental (`IOU_PBUF_RING_INC`): one buffer takes many CQEs at a rising offset while `F_BUF_MORE` is set |
| Fixed buffers | Each sub-buffer is registered, so the backend can `WRITE_FIXED` from it. If registration fails, `for_connection` returns an `io::Error` holding the `RegisterError`, and the transport falls back to classic |
| `bgid` | From a thread-local pool (64 ids); freed on drop |
| Size | `ring_bytes` per connection, chosen by the transport (`iotgt-nvme`: `--recv-buf-mb`, default 0 = off). 8 GiB or more is refused with `InvalidInput`: the size of a sub-buffer must fit `u32` |

Buffer bookkeeping. A transport makes only the calls `borrow` and
`release`; the reader alone makes the others:

| Call | `unsafe` | Effect |
|---|---|---|
| `recv_off(bid)` / `recv_advance(bid, len)` | `recv_advance` | Where the next chunk of `bid` starts |
| `recv_done(bid)` | yes | Reader is done with `bid`. Re-provide now if no borrows, else mark `awaiting` |
| `borrow(bid)` / `release(bid)` | `release` | A retained write holds `bid`. The last `release` re-provides if `awaiting` |
| `provide_gen()` / `wait_for_provide(since)` | no | Park the reader until a buffer comes back |

### 4.2 `fill` in ring mode

```text
  cur chunk has unconsumed bytes?  -> return them (same bid)
  cur chunk fully consumed:
      if !buf_more: ring.recv_done(bid)
      cur = None
  loop:
      no armed op?  armed_gen = provide_gen(); op = recv_multi(fd, bgid)
      match op.next().await:
        Some(Ok(chunk)):
            if !chunk.more: op = None        (re-arm next time)
            off = recv_off(bid); if buf_more: recv_advance(bid, len)
            cur = chunk; return buf(bid)[off .. off+len]
        Some(Err(ENOBUFS)):                  (both buffers out)
            op = None; wait_for_provide(armed_gen).await
        Some(Err(e)): return Err(e)
        None: return EOF
```

Two details of the `ENOBUFS` path:

- **`armed_gen` is taken when the operation is armed, not when it
  parks.** The kernel can fill both buffers and queue `ENOBUFS` before
  userspace drains the earlier CQEs and re-provides those buffers.
  Comparing with the arm-time generation sees those re-provides and
  re-arms at once, instead of parking forever.
- **Why park at all.** Re-arming at once would be a busy loop. It would
  starve the slot tasks whose writes give buffers back.

### 4.3 Retaining a payload in place (transport side)

In ring mode a transport can keep a write payload where the kernel put
it.

| Case | What the transport does |
|------|-------------------------|
| The whole payload lies in the current sub-buffer, from its start | calls `ring.borrow(bid)` and gives the slot `SlotData::ring(..)` pointing into the ring. No copy; only the digest, if any |
| Otherwise | copies from the window into the slot's leased buffer |

Which payloads qualify is the transport's rule (`iotgt-nvme`:
`try_retain_payload`, in that repository's
[`docs/nvme-tcp.md`](https://github.com/io-target/iotgt-nvme/blob/main/docs/nvme-tcp.md)).

The borrow is released when the slot's data drops at `release_tag`. It
goes through the `RingProvider` handle, so `iotgt::engine` does not
depend on `iotgt_io`.

`BufRing::release` and `RingProvider::release` are `unsafe`. Each call
must give up a borrow the caller holds, because an extra release hands
the buffer back to the kernel while a write still reads it.
`SlotData::ring` takes the borrow over, and its drop makes the one
release, so to release, a transport writes `unsafe` only inside its
`RingProvider::release`, where it forwards to `BufRing::release`.

## 5. Invariants

1. **No steady-state allocation.** Classic: the scratch buffer is
   allocated once in `new()`. Ring: the ring is allocated once per
   connection. `read_direct_vectored` builds its `msghdr` on the
   stack.
2. **No locks, no atomics** on our side (the ring tail is a release
   store shared with the kernel).
3. **One outstanding recv.** Classic `fill` recvs only when the window
   is empty. The direct tail runs only after the window is drained, and
   it is the next bytes on the stream, so nothing is reordered. Ring
   mode has one multishot op, and the direct path is off.
4. **Protocol-blind and slot-blind.** Byte windows and caller iovecs
   only.
5. **The socket outlives every op on it.** Each op's slab entry holds
   a `SharedFd` clone until its terminal CQE.
6. **Cancellation safety** comes from the reactor's orphan protocol,
   not from reader state.
7. **A ring buffer is never re-provided while borrowed** (checked by a
   `debug_assert` in `kernel_provide`).

## 6. StreamReader vs StreamSender

| | `StreamSender` | `StreamReader` |
|---|---|---|
| Direction | push: drain work, ship | pull: read, decode, branch |
| Protocol seam | staging closure the harness calls | byte source the transport calls |
| Slot knowledge | generic `C`/`W`; calls `release_tag` | none |
| Uses | `iotgt::engine` + `iotgt_io` | `iotgt_io` only |
| Hard part | ZC notif lifetime, double buffer, anti-deadlock | raw-pointer `MSG_WAITALL` recv; ring offsets and `ENOBUFS` park |
| State held across awaits | ZC notifs -> `Drop` tripwire | none -> no tripwire |
| Digest | computed while staging, over slot segments | computed by the transport |
