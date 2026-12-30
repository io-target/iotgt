# iotgt Architecture Guide

<!-- Every Mermaid diagram below except the sequence diagram starts with
     `config: layout: dagre` front matter. GitHub's renderer defaults to
     the ELK layout, a 1.5 MB script that each diagram loads in its own
     iframe; with eight diagrams on one page, Firefox can miss GitHub's
     10-second render deadline and show "Unable to render rich display".
     Keep the front matter on new diagrams. -->

This guide explains how the `iotgt` library is built. It is written for
a reader who is new to the code. It is also the as-built spec: when the
code changes, this file changes with it.

Section numbers are stable. Other documents point at them (for example
"library spec §5").

| Related document | What it covers |
|------------------|----------------|
| [`stream-sender.md`](stream-sender.md) | the shared send path, step by step |
| [`stream-reader.md`](stream-reader.md) | the shared receive path, step by step |
| [`roadmap.md`](roadmap.md) | what comes next |
| [`iotgt-nvme` spec](https://github.com/io-target/iotgt-nvme/blob/main/docs/architecture.md) | the NVMe target built on this library |

## Index

- [Start here](#start-here)
  - [What iotgt is](#what-iotgt-is)
  - [Words used in this guide](#words-used-in-this-guide)
  - [The life of one command](#the-life-of-one-command)
- [1. The core idea: bounded concurrency](#1-the-core-idea-bounded-concurrency)
  - [1.1 The slot lifecycle model](#11-the-slot-lifecycle-model)
- [2. Process and thread model](#2-process-and-thread-model)
  - [2.1 Assembly: what the harness `spawn()` wires up](#21-assembly-what-the-harness-spawn-wires-up)
- [3. Module map, cross-module call flow](#3-module-map-cross-module-call-flow)
  - [3.1 Queue thread: the per-connection task set](#31-queue-thread-the-per-connection-task-set)
- [4. Reactor: io_uring under Tokio current-thread](#4-reactor-io_uring-under-tokio-current-thread)
  - [4.1 The entry-ownership model](#41-the-entry-ownership-model)
- [5. Transport contract](#5-transport-contract)
  - [5.1 NBD on the refactored base](#51-nbd-on-the-refactored-base)
  - [5.2 The teardown model](#52-the-teardown-model)
- [6. RDMA verbs/CM layer (`iotgt::rdma`, feature `rdma`)](#6-rdma-verbscm-layer-iotgtrdma-feature-rdma)
- [7. Backend trait](#7-backend-trait)
- [8. Buffer strategy](#8-buffer-strategy)
- [9. Control plane](#9-control-plane)
- [10. CPU affinity and NUMA](#10-cpu-affinity-and-numa)
- [11. Testing strategy](#11-testing-strategy)
  - [11.1 Proofs](#111-proofs)
- [12. Milestones](#12-milestones)
- [13. Risks](#13-risks)

## Start here

### What iotgt is

`iotgt` is a Rust library for building a **storage target**: a server
that receives read and write commands from hosts over a network and runs
them on storage.

The library knows no storage protocol. A **frontend** adds the protocol.

```mermaid
---
config:
  layout: dagre
---
flowchart LR
    host["Host<br/>(initiator)"] -- network --> fe
    subgraph process["one target process"]
        fe["Frontend<br/>protocol: NVMe, test blk, ..."]
        lib["iotgt library<br/>threads, queues, buffers, io_uring"]
        be["Backend<br/>null / memory / file / block device"]
        fe --> lib --> be
    end
```

| Part | Who writes it | Example |
|------|---------------|---------|
| Frontend | the protocol author | `iotgt-nvme` (own repository), `blk` (test only, `tests/blk_common/`) |
| Library | this repository | everything in `src/` |
| Backend | built in, or the frontend's own | `Null`, `Memory`, `File` |

### Words used in this guide

| Word | Meaning |
|------|---------|
| Queue | one connection from a host, with a fixed number of commands in flight |
| Depth (`sqsize`) | that fixed number, set when the connection is set up |
| Slot | the memory and state for one in-flight command |
| Tag | the index of a slot |
| Queue thread | a thread that owns queues: the admin thread or an IO thread |
| Ring | an io_uring instance; each queue thread has its own |
| Reactor | the code that submits operations to the ring and wakes tasks on completion |
| Mailbox | the only way to send something into a queue thread |
| Transport | the frontend's code for one kind of connection (TCP, RDMA) |
| Backend | the storage that commands run on |
| Lease | buffer pages borrowed from the queue's pool for one command |

### The life of one command

```mermaid
sequenceDiagram
    participant H as Host
    participant R as recv loop
    participant S as slot task
    participant B as backend
    participant T as send loop
    H->>R: command (+ write data)
    R->>S: get a tag, fill the slot, submit
    S->>B: read / write / flush
    B-->>S: done
    S->>T: push the response
    T->>H: response (+ read data)
    T->>S: release the tag (slot is free again)
```

All of this, for one queue, runs on one thread. Sections 1 to 5 explain
each piece.

## 1. The core idea: bounded concurrency

A queue has a fixed depth. iotgt builds its scheduling on that bound,
like SPDK's request tracker, but in async Rust.

| Rule | How |
|------|-----|
| Fixed slots | installing a queue allocates exactly `sqsize` slots (`SlotArray<C>`, `iotgt::engine::slotq`) |
| One task per slot | each slot has one long-lived task: wait for command → run it → wait for backend → queue response |
| Tag = slot index | the transport uses the slot index as its transfer id (on the wire, or as the low 32 bits of an RDMA `wr_id`). The protocol's own request id is stored in the slot and echoed. There is no id → slot map |
| Cheap wakeups | a same-thread `Cell<Option<Waker>>`: no atomics, no channels, no allocation |

A slot moves through five states:

```mermaid
---
config:
  layout: dagre
---
stateDiagram-v2
    [*] --> Free
    Free --> Receiving: claim_tag / await_tag
    Receiving --> Ready: submit
    Ready --> Executing: await_command
    Executing --> Responding: begin_respond
    Receiving --> Responding: respond_receiving (error reply)
    Responding --> Free: release_tag
```

Result on the steady-state IO path: **no allocation, no atomic
read-modify-write, no locks**.

### 1.1 The slot lifecycle model

[`src/engine/Slotq.model/`](../src/engine/Slotq.model/Slotq.tla) is a TLA+
model of this lifecycle. `testing/tlc.sh` lets the model checker TLC try
every interleaving of the recv path, the slot tasks and the send path. It
does so for a few slots: 3 with a transport that follows §5, and 2 with
one that calls any method in any state. Even there only the recv path
claims tags, and only a slot's own task polls its `await_command`.

| Checked | With which transport |
|---------|----------------------|
| a slot changes state only along the arrows above | both |
| `executing` is the number of slots in Executing | both |
| a tag is on the freelist exactly when its slot is Free, and only once | both |
| a call in the wrong state poisons the queue and changes no slot, counter or freelist | misbehaving |
| the first violation is kept | misbehaving |
| the queue is never poisoned | legal |
| a release or a poisoning wakes a parked `await_tag` | both |
| with a parked `await_tag`, such a release always comes | legal |

The last row assumes that `exec` returns and that the send path releases
every tag it was given. If the send path dies first, the claim sleeps
([`roadmap.md`](roadmap.md) §3, item 2).

Each row also has a deliberately broken variant of the model, in
`SlotqBroken.tla`. The script fails if TLC does not find it wrong.

The model leaves out the data buffers, the poison hook, and tags out of
range (`slot()` panics on them). The send list, waiting for pool pages
and teardown are in a second model that extends this one (§5.2). It does
not check that a slot task gets the command submitted to it.

The model's link to the code is **trace replay**. `tests/slotq_trace.rs`
drives a real `SlotArray` of 2 slots. After each call it records the slot
states, `executing()`, `free_tags()`, `violation()`, and which tasks are
parked: polled to `Pending`, and not woken since. `testing/tlc.sh` then
lets TLC check that each trace is a behaviour of the model:

| Replayed trace | With which transport |
|----------------|----------------------|
| a whole lifecycle, the slot task parked first; the freed tag is claimed again | legal |
| respond while receiving, after a `stash_cmd` | legal |
| backpressure: no free tag, `await_tag` parks, a release wakes it, and it claims | legal |
| each refused transition: `submit`, `stash_cmd`, `respond_receiving`, `begin_respond` and `release_tag`, each in its four wrong states, then a second refused call | misbehaving |
| a refused call wakes a parked `await_tag`, which then ends | misbehaving |

`claim_tag` has no refused trace: the freelist holds only Free slots. The
script also replays a wrong trace, the lifecycle without its
`begin_respond`, and fails if the model allows it. A replay says nothing
about calls in an order that no trace has. All limits are at the top of
`Slotq.tla`.

## 2. Process and thread model

One process serves one listening port. `iotgt::harness::spawn` starts
it.

```mermaid
---
config:
  layout: dagre
---
flowchart TB
    host["hosts"] --> ctl
    ctl["iotgt-control<br/>accept, handshake, control socket"]
    ctl -- "mailbox: Admin" --> admin["iotgt-admin<br/>own ring, never pinned"]
    ctl -- "mailbox: Io(n) or Any" --> io["iotgt-io0 ... ioN-1<br/>own ring each, pinned"]
```

| Thread | Runtime | Job |
|--------|---------|-----|
| `iotgt-control` | Tokio current-thread | accept, handshake, route, control socket (§9) |
| `iotgt-admin` | own ring | every connection routed `Admin` |
| `iotgt-io0..N-1` | own ring, slots, buffers | IO connections; pinned to CPUs (§10) |

**Why the handshake runs on the control thread.** The routing key (a
queue id, if the protocol has one) is known only after the handshake.
Handshakes are rare, so one thread is enough.

**Routing.** The handshake returns a `Route`:

| `Route` | Goes to |
|---------|---------|
| `Admin` | the admin thread |
| `Io(n)` | IO thread `n % N` |
| `Any` | the next IO thread, round-robin |

**Mailbox rule.** A queue thread can be reached only through its
mailbox (`iotgt_io::mailbox`):

- It is a mutex-protected queue plus an eventfd doorbell.
- The queue thread keeps a poll armed on the eventfd in its ring, so a
  doorbell wakes it even inside `io_uring_enter`. A poll takes nothing
  from the eventfd, so a `recv` future can be dropped at any time. Test:
  `iotgt-io/tests/uring_mailbox.rs`.
- Queue-thread handles are not `Send`. Only the mailbox sender crosses
  threads.

**Extra threads.** A transport may add its own. An RDMA transport runs
the `iotgt::rdma` CM listener on a thread with its own reactor. Its
accepted connections go to the same admin and IO threads.

### 2.1 Assembly: what the harness `spawn()` wires up

A frontend builds a `TargetConfig<P>` (library knobs plus the protocol's
own `proto: P`) and calls `iotgt::harness::spawn::<T>()` with its
`Transport` `T` (§5).

```text
spawn::<T>() → thread "iotgt-control" → control_loop::<T>():
  T::bind(); T::build_port()     the protocol's port state, once per bind
  spawn_control_api()            the control socket (§9)
  loop select!
   ├─ T::accept() → handle_accept():
   │    ensure_pool_up()        start admin + N IO threads if down
   │    active += 1             reject past MAX_CONNECTIONS (256)
   │    spawn T::handshake(...) → (Route, conn)
   │                            dropped at handshake_timeout
   │    mail conn to its queue thread
   └─ idle.tick() → stop the threads after the grace window

queue thread: QueueRuntime (own ring), loop mailbox.recv():
  Conn      → spawn_local(T::run_queue(conn, on_ctx))
  Stats     → snapshot own counters, reply
  Event     → offer a T::Event to live admin connections (admin thread)
  Shutdown  → return (ring drops)
```

**The thread pool is lazy.** Queue threads exist only while hosts are
connected.

```mermaid
---
config:
  layout: dagre
---
stateDiagram-v2
    Down --> Up: first accept (ensure_pool_up)
    Up --> Down: no connection for the grace window (teardown_pool)
```

| Topic | Behavior |
|-------|----------|
| Grace window | `TargetConfig::idle_teardown`. `None` = never stop. The frontend picks the default (`iotgt-nvme`: 30 s) |
| Connection count | `active`; a `ConnPermit` decrements it when the connection closes |
| Handshake deadline | `TargetConfig::handshake_timeout`, required (`DEFAULT_HANDSHAKE_TIMEOUT`: 10 s). It covers all of `T::handshake`, starting right after the accept. When it passes, the handshake future is dropped, which closes the connection and frees its slot; the control thread logs the peer and the reason. Without it, 256 peers that stop sending would lock out every other host for good. It bounds how long a peer holds a slot, not how many it takes: there is no per-peer limit, so peers that keep reconnecting still compete for slots. It does not cover setup a transport does in `run_queue` |
| Startup | each queue thread builds its ring and reports ready or an error. All or nothing: if one fails, the rest stop, the pool stays down, and the next accept retries |
| While down | a stats query returns zeros; a protocol event is a no-op (the change is already in the port state) |
| Dead thread | its mailbox closes and returns messages to the sender. A connection routed there is closed at once. A stats request fails fast ("thread unresponsive"). The thread is not restarted; the pool is rebuilt only after an idle teardown |
| Leaked connection | it never returns its permit (§5, step 6). It holds one of the 256 connection slots until the process restarts. `GET_STATS` reports the count as `leaked_connections` |

## 3. Module map, cross-module call flow

The repository has two crates, released together with one version number:

- [`iotgt-io`](../iotgt-io) is the I/O layer: reactor, operation futures,
  mailbox, `BufRing`, `sendbatch` (§4). It depends on no other crate of this
  project, and can be used without `iotgt`.
- `iotgt` is the rest, in eight modules, and the first user of `iotgt-io`.
  Its signatures carry `iotgt_io` types, so a frontend depends on both.

A module may import only what is below it.

```mermaid
---
config:
  layout: dagre
---
flowchart TB
    fe["frontends: iotgt-nvme, blk (test)"] --> harness
    harness --> control
    harness --> cpus
    harness --> engine
    harness --> io
    control --> backend
    control --> cpus
    control --> engine
    backend --> engine
    backend --> io
    queue --> engine
    queue --> io
    stream --> engine
    stream --> io
    rdma --> engine
    rdma --> io
    fe -.-> queue
    fe -.-> stream
    fe -.-> rdma
    fe -.-> io["crate iotgt-io"]
```

| Module | Role | Feature | May import |
|--------|------|---------|------------|
| [`harness`](../src/harness) | `spawn()`, `TargetConfig<P>`, `Transport` trait, `Route`, queue-thread pool, control loop, `fork_per_port`, control client | `harness` | engine, cpus, control, `iotgt_io` |
| [`control`](../src/control) | control socket server (`CtlOps`, `GET_STATS`), `BackendConfig` | `control` | engine, backend, cpus |
| [`backend`](../src/backend) | built-in backends (`AnyBackend`) | always | engine, `iotgt_io` |
| [`queue`](../src/queue) | queue lifetime `Queue<C, W>`: install, one task per slot, teardown | always | engine, `iotgt_io` |
| [`stream`](../src/stream) | `StreamSender` (gather and zero-copy send), `StreamReader` (buffered receive) | always | engine, `iotgt_io` |
| [`rdma`](../src/rdma) | RDMA verbs and connection manager (§6) | `rdma` | engine, `iotgt_io` |
| [`engine`](../src/engine) | `slotq`, `BufPool`, `ConnPermit`, `Backend` trait, limits | always | nothing, not even an external crate (but `vstd` under `verify`) |
| [`cpus`](../src/cpus) | even CPU grouping by locality | always | nothing |

Rules that keep it clean:

- **The library names no protocol type.** The harness reaches protocol
  state only through the `Transport`'s associated types. `control`
  reaches it only through `CtlOps`. `Queue<C, W>` is generic over the
  command and send-work types. `StreamSender` is driven by transport
  closures. `rdma` carries connection private data as opaque bytes.
- **`tests/layering.rs` checks the table.** A `crate::<sibling>` path
  outside the allowed set fails the test. So does `iotgt_io` in `engine`,
  `cpus` or `control`, and any external crate in `engine` but `vstd`, the
  library of Verus, which only the internal feature `verify` brings in.
- **Features.** `control`, `harness` and `rdma` are on by default.
  `rdma` links the system rdma-core and needs libclang to build. Use
  `default-features = false` to build without it.
- **Visibility.** Items private to a module are `pub(in crate::<module>)`.
  `pub(crate)` marks only the few items one module gives a sibling.

### 3.1 Queue thread: the per-connection task set

The transport's `run_queue()` installs an `iotgt::queue::Queue<C, W>`.
The tasks of one connection never call each other. They meet only in the
queue.

```mermaid
---
config:
  layout: dagre
---
flowchart LR
    recv["recv loop<br/>(transport)"] -- "claim_tag / await_tag, submit" --> q
    q["QueueCore&lt;C&gt;<br/>+ send list"] -- "await_command" --> slot["slot tasks × sqsize<br/>(iotgt::queue)"]
    slot -- "begin_respond, push work" --> q
    q -- "drain send list" --> send["send loop<br/>(transport)"]
    send -- "release_tag" --> q
```

A stream transport runs a recv loop and a send task. An RDMA transport
runs one reap loop that does both.

| From → to | What crosses |
|-----------|--------------|
| harness → transport | `T::build_port`, `T::ctl_ops`, `T::handshake`, `T::run_queue(conn, on_ctx)`. `on_ctx` registers per-connection stats and the admin connection's event link |
| transport → `iotgt-io` | operation futures, mailbox |
| transport → engine | `QueueCore<C>` / `SlotArray` API. The send-work type `W` belongs to the transport |
| transport → queue | `Queue::install`, `start(exec)`, `spawn_sender` (stream transports), `shutdown(unwedge, R)` |
| transport → stream | `StreamSender`, `StreamReader` |
| protocol → backend | `Backend` trait (§7) |
| control → protocol | `CtlOps::handle`, `CtlOps::stats_extra` |

## 4. Reactor: io_uring under Tokio current-thread

The reactor is the crate [`iotgt-io`](../iotgt-io). The source files
named in this section are in its `src/`.

What 0.1.0 of the crate promises is in its crate doc, section "Stability".
The public API is listed in [`iotgt-io/api/`](../iotgt-io/api), without and
with the feature `unstable`. `scripts/public-api.sh` compares the listings.

Each queue thread runs a `QueueRuntime`:

- Tokio current-thread plus a `LocalSet`, used only as a task scheduler.
- **No** Tokio IO driver and no Tokio timer.
- A thread-local reactor that owns the ring.

| Topic | As built |
|-------|----------|
| Ring flags | `SINGLE_ISSUER`, `DEFER_TASKRUN`, `CQSIZE`. Default SQ 256, CQ 1024 |
| Requests | a constructor in `ops.rs` says what it wants as a request: a plain `Copy` struct, at most 40 bytes, one per kind of operation (19, in `request.rs`). It owns no memory: its pointers follow the constructor's contract. The submit path is generic over the trait `ToSqe`, whose `impl` for the struct gives the SQE. They are in `sqe.rs`, the only file that names an io_uring opcode for an operation. `ops::submit` takes any request and returns the future that belongs to its type (`Request::Op`). It is `unsafe` and keeps nothing alive, neither memory nor fd; most functions of `ops` are one line over it, or over a private form that also keeps a `SharedFd`. The structs and `submit` are always compiled, but public only with the feature `unstable`; `RecvMulti` is private, and compiled only with it. `ToSqe` is private, so no other crate can add a request or get its SQE. Why: [`docs/spec/generic-operation.md`](spec/generic-operation.md) |
| Operation lifecycle | submitting a request claims a slab entry (`user_data` = its key) and queues the SQE (a syscall only if the queue is full). A poll stores the waker. On the CQE: store a `Completion` and wake |
| Completions | a `Completion` is the CQE's result and flags as they came (8 bytes), with private fields. Op futures and the reactor ask its methods: `io()`, `more()`, `ring_buffer()`, `zc_copied()`, `accepted_fd()`. Nothing is decoded before that. `cqe.rs` is the only file that knows io_uring's completion flags. The type is private to `iotgt-io` |
| Parking | no `io_uring_enter` while tasks run. When idle: reap, run transport park-probes (RDMA CQ drain; `add_park_probe` returns a `ParkProbe`, whose drop removes the probe), then `submit_and_wait(1)` with a 1 s safety timeout. So: one syscall per idle → busy change, none under full load |
| Poll mode | a transport can make the park hook spin instead of sleep (`iotgt-nvme`'s RDMA `--poll`) |
| Fixed tables | 1024 buffer slots and 64 file slots per ring, reserved at ring setup. A connection's data pool must register, or it is refused (§5, Install); a queue thread whose ring gets no buffer table does not start, and `harness::spawn` fails on a kernel without the ops; a backend file that cannot stays on its plain fd. A failure is a `RegisterError`: `NoReactor`, `Unsupported` (kernel before 6.15), `TableFull`, or `Refused(errno)`. `Refused(ENOMEM)` on a buffer is nearly always `RLIMIT_MEMLOCK`; `Refused(EMFILE)` on every file means `RLIMIT_NOFILE` is below 64. Test: `tests/uring_register_error.rs` |
| Timers | `IORING_OP_TIMEOUT` futures. The control thread uses Tokio time |
| Cancellation | the **slab entry** owns kernel-visible memory, not the future, and holds a `SharedFd` clone of the socket or eventfd it names: a socket op takes `&SharedFd`, so its fd cannot close, and its number cannot be reused, before the final CQE. A dropped future marks its entry orphaned. The reactor sends a best-effort `ASYNC_CANCEL` and frees the entry only on the final CQE. A result that no future takes is thrown away; if it is an accepted connection, the reactor closes it (accepted sockets have `SOCK_CLOEXEC`). Disk ops take a `BackendFd` instead and are `unsafe`: the backend keeps its file open. Test: `iotgt-io/tests/uring_drop_stress.rs` |
| Fixed files | a slot in the ring's file table belongs to one open `BackendFile`, never to an fd number. Dropping the file, on any thread, bumps a process-wide count. Each reactor compares that count (one atomic load) when it parks and before it registers a file. If it moved, and no abandoned disk op is still in flight, the reactor clears the closed files' slots; an idle thread does so within its 1 s park timeout. A queue thread that lets go last closes the fd on a short-lived, unpinned thread, as a close can be slow. Test: `tests/backend_fd_reuse.rs` |

**Runtime cost of holding the fd.** The `SharedFd` clone in the slab
entry is not free. Every socket op now does a reference-count increment
when it is built and a decrement when its entry is freed (non-atomic,
so the IO path still has no atomic read-modify-write), plus one extra
load to read the fd number. Every slab entry, disk ops' included, grows
by 16 bytes, from 88 to 104. Measured on a 5.4 GHz P-core in December
2026, against the raw-fd version this replaced:

| Workload | Change |
|---|---|
| A send + recv loop on a socketpair: nothing but socket ops, the worst case | +23 to +47 user instructions per op; user cycles flat; wall time about +1% |
| iotgt-nvme over TCP loopback, 4 KiB random read, 2 connections × QD 32, about 616k IOPS | +41 user instructions per IO (+0.9%); IOPS, p99 latency and CPU time per IO unchanged within noise (±0.3%) |

The mailbox doorbell and the CM event channel use the `Arc`-shared
form, an atomic increment per wait, on the control path only.

Alternatives that were rejected:

| Option | Why not |
|--------|---------|
| tokio-uring | no multishot recv, no provided-buffer rings, no `SEND_ZC` notification control; owned buffers fight preallocated slots; maintenance mode |
| A custom executor | Tokio's scheduler is cheap and proven. Only the wait primitive needed replacing |

**Drivers.** All of the above is the io_uring driver, the one that is
built by default. `--cfg iotgt_compio` builds another one in its place, on
[compio](https://github.com/compio-rs/compio)'s epoll driver and thread
pool. It shows that nothing above `iotgt-io` depends on io_uring; it is not
meant to be fast.

| | io_uring | compio |
|---|---|---|
| Code | `reactor.rs`, `sqe.rs`, `cqe.rs`, `probe.rs` | the same four parts in `compio/`; `lower.rs` has its trait, `ToCompio` |
| Shared | `common.rs` (counters, limits, slot tables, park-probes), the slab entries and op futures of `op.rs`, `ops.rs`, the mailbox | |
| Waits in | `io_uring_enter` | `Proactor::poll`, from the same park hook |
| Socket ops | the kernel's | one non-blocking call, tried at once and then each time epoll says that the fd is ready |
| File ops | the kernel's | blocking calls on compio's thread pool, each on a duplicate of the fd that its entry holds: the call may start after the caller has closed the file |
| Timers | `IORING_OP_TIMEOUT` | the reactor keeps the times, and polls no longer than until the next one. So a sleep needs no fd, and `drain` and teardown wait also when the process has none left |
| Last completion of an op | its final CQE | compio drops the op, and so no longer uses it |
| Cancelling | `ASYNC_CANCEL` | an op that waits for an fd ends at once; a call on the pool runs to its end |
| Fixed tables | see above | a buffer slot is handed out, but pins nothing; no file slots |
| Not supported | | multishot recv, zero-copy send, a poll for anything but `POLLIN` or `POLLOUT` alone. Submitting one returns `Unsupported`, and `probe()` says so for the first two |
| Rust | 1.88 | newer: `compio-buf` 0.8.4 builds on 1.98, not on 1.91 |

So the invariant "no steady-state allocation, no locks, no atomic
read-modify-write on the IO path" holds only for the io_uring driver:
compio allocates each op, and its thread pool uses locks. The model below
describes only the io_uring driver, too. Limits of the pool: it has at
most 256 threads per queue thread, and if all are busy the next file op
holds up the queue thread; and its threads inherit the queue thread's CPU
affinity. If the system refuses it a new thread, the file op ends with
`EAGAIN`. The module doc of `iotgt-io/src/compio/` lists the other differences.

### 4.1 The entry-ownership model

[`iotgt-io/src/Reactor.model/`](../iotgt-io/src/Reactor.model/Reactor.tla) is a
TLA+ model of the Cancellation row above. `testing/tlc.sh` lets TLC try
every order of building, polling and dropping ops, entering, reaping, and
the kernel's completions. It does so for 3 ops, one of them multishot, on
2 slab keys, so that keys are reused.

| Checked |
|---------|
| an entry is freed only on its terminal CQE |
| dropping a future before that orphans its entry and does not free it |
| no entry is freed twice: a future removes only its own |
| no entry leaks: each has a live future, or is an orphan whose terminal CQE is not reaped yet. And each live future has its entry |
| an orphaned entry holds no unread result |
| a CQE never finds another op's entry at its key |
| nor does an `ASYNC_CANCEL` find another op |
| an orphaned entry is freed in the end, or `Reactor`'s drop gives up and leaks it (2 ops only) |

Each row also has a deliberately broken variant of the model, in
`ReactorBroken.tla`. The script fails if TLC does not find it wrong.

The cancel row is not obvious. An op can complete just before it is
dropped. Its cancel is then still queued when the entry is freed, and the
next op can get the same key. The cancel misses that op only because the
kernel takes SQEs in order, and the new op's comes later. A flag that lets
the kernel reorder them would break this.

The model trusts the kernel to do that, to match a cancel by `user_data`,
to end each op with exactly one CQE without `F_MORE`, and to end a
cancelled op. The last row also assumes that the thread keeps parking.

Left out: what an entry holds (it is freed with the entry), what a result
carries (such as an accepted fd), the caller's memory that a raw op names,
wakers and parking, the fixed tables, a push that fails, an enter that
takes only a part of the queue, and CQ overflow.
All limits are at the top of `Reactor.tla`.

**Replay.** `testing/tlc.sh` also runs
`iotgt-io/tests/uring_drop_stress.rs`. Its tests record each op they
build, poll and drop, and every wait. TLC must
find a run of the model that shows the same (`ReactorTrace.tla`), and none
once the recording is falsified (`trace/*.cfg`).

| A test sees | It cannot see without a change of the reactor |
|---|---|
| an op's slab key, and what a poll returned | an entry's `terminated` and `orphaned` flags |
| how many entries the slab has | which entry a reap freed |
| how many SQEs were pushed and CQEs reaped, and how often the thread waited | single CQEs and their flags, and when the kernel took an SQE |
| | what `Reactor`'s drop does |

TLC searches for the hidden steps that fit. Their number grows with the
factorial of the entries freed in one wait. So the drop of 1000 ops is not
replayed, but the same test with 4 is. Nor are the dropped accepts: their
tests check that the connection is closed, which the model leaves out.
What `Reactor`'s drop does is only in the model.

## 5. Transport contract

A frontend plugs in by implementing `iotgt::harness::Transport`.

| Item | Kind | Purpose |
|------|------|---------|
| `Listener`, `Raw` | types | the listening endpoint and one accepted, not yet set up connection |
| `Conn` | type | a connection after the handshake. It is mailed to its queue thread, so it must be `Send` |
| `bind`, `accept` | hooks | listen and accept raw connections. `accept` must be cancel-safe |
| `peer` | hook | the peer's name, for logs |
| `handshake` | hook | finish setup, return `(Route, Conn)`. Dropped at `handshake_timeout`, so it must be safe to drop at any await point |
| `run_queue` | hook | serve one connection on its queue thread |
| `Config` | type | protocol settings, carried in `TargetConfig::proto` |
| `Port` | type | protocol state shared by all connections |
| `build_port` | hook | build the `Port`, once per bind |
| `Event` | type | a message from the control thread to admin connections |
| `ctl_ops` | hook | the protocol's control operations (§9) |
| `OWNER_KEY` | constant | the name of the owner id in per-queue stats |

A transport does six things. This list is the authoritative statement.

**1. Setup (control thread).** Handshake far enough to learn the routing
key, then return a `Route` (§2). A protocol without queue ids returns
`Any`. Admission is counted with a `ConnPermit`. The harness drops a
handshake that outlasts `handshake_timeout` (§2.1). A transport that
finishes setup in `run_queue` needs its own deadline there.

**2. Install (queue thread).** `Queue::install` allocates the slots, the
send list and the buffer pool, and registers the pool as an io_uring
fixed buffer. If that fails, `install` returns the `RegisterError` (§4,
"Fixed tables"): the transport logs it and drops the connection. Its
text says what to change. The usual cause is `RLIMIT_MEMLOCK`. Unless the
target has `CAP_IPC_LOCK`, that per-user limit needs headroom above the
pools of all connections: recv rings, zero-copy sends in flight, pools
still draining or leaked and, on some kernels, the io_uring rings count
against it too. `Queue::start(exec)` spawns one task per slot. All memory
is allocated here, once, on the owning thread (NUMA first-touch).

**3. Receive.** Get a tag, fill the slot, call `submit`.

| Case | What to do |
|------|------------|
| No free tag | this is **backpressure, not an error**. A correct host at full depth may send command N+1 before the send completion frees tag N |
| Intake may block (stream transports) | park in `await_tag`, but not while holding every tag yourself, not yet submitted: nobody else could free one |
| Intake must not block (RDMA) | use `claim_tag` and park the command |
| A command is bad | `respond_receiving`, then push an error reply |
| The host breaks the protocol | send the protocol's termination message, then close. Never panic, never drop silently |

`submit` also marks the queue active (one `Cell` store). A protocol's
liveness timer reads it with `take_activity`.

**4. Slot task.** `await_command` → run the command → `begin_respond` →
push the send work `W`. `iotgt::queue` runs this loop. The transport
supplies `exec`.

- Only the slot task calls `begin_respond`.
- `begin_respond` and `respond_receiving` return `bool`. On `false`, push
  no send work.
- Every state change is checked, in release builds too. An illegal one
  (for example a double `release_tag`) is **refused** and poisons the
  slot array (`SlotArray::violation`; the first one is kept). A parked
  `await_tag` then returns `None`. The transport closes the connection
  and logs an error. It sends no protocol error: the host did nothing
  wrong.

**5. Send.** Drain the send list and ship. Then call `release_tag`
**only when the kernel or NIC no longer reads slot memory**:

| Send kind | Release at |
|-----------|------------|
| Copy send | the send CQE |
| Zero-copy send (`SENDMSG_ZC`) | the zero-copy notification |
| RDMA | the SEND completion |

This is the memory-safety line.

**6. Teardown.** The transport stops intake. `Queue::shutdown(unwedge, R)`
does the rest. `R` is the transport's resources: socket or verbs
objects, plus the `ConnPermit`.

```mermaid
---
config:
  layout: dagre
---
flowchart LR
    a["stop intake"] --> b["close buffer pool"]
    b --> c["wait: executing = 0"]
    c --> d["close send list,<br/>unwedge (Signal)"]
    d --> e["wait: send task ended<br/>and executing = 0"]
    e --> f["free R"]
    e -. "sender still running" .-> g["unwedge (Abort)"]
    g --> e
    e -. "time budget used up,<br/>or send task panicked" .-> leak["leak queue and R"]
```

| Point | Detail |
|-------|--------|
| Closing the pool | a `lease_await` that cannot be served at once returns `false`, and the frontend fails the command (`iotgt-nvme`: `ABORT_QUEUE`). The pages it would wait for can no longer be freed |
| Unwedge | `Signal` first (TCP: shut the socket down). If the sender is still running after a tenth of the budget, `Abort` (TCP: abort the connection, which drops unacknowledged zero-copy data) |
| Leak, not use-after-free | each wait has a time budget. If a backend or a send never finishes, the queue and `R` are leaked. The same happens if the send task panics, or a started queue is dropped without `shutdown` |
| When it is decided | once, after the last wait. A timeout on the first wait still goes on to `Signal` and the second wait |
| Counting a leak | the transport does it: on `Teardown::Leaked` it calls `iotgt::engine::permit::record_leaked_connection()` (or `ConnPermit::leak()`) |
| Cost of a leak | see "Leaked connection" in §2.1 |

How `iotgt-nvme`'s two transports fill in each step is in
[its spec](https://github.com/io-target/iotgt-nvme/blob/main/docs/architecture.md).

### 5.1 NBD on the refactored base

NBD (`iotgt-nbd`) is not built. This is how it would map, as an example
of a second protocol:

| Piece | NBD |
|-------|-----|
| Command `C` | `NbdCmd`: flags, type, cookie, offset, length |
| Send work `W` | `NbdReply`: cookie, error, data length |
| Request id | the cookie, stored in the slot and echoed |
| Depth | chosen by the server, so the recv loop parks in `await_tag` |
| Write data | follows the 28-byte request header; large tails use `StreamReader`'s direct-to-slot path |
| Read reply | `GatherBatch` with a 16-byte reply header |
| Setup | fixed-newstyle negotiation on the control thread; `Route::Any` |

**The smallest working frontend** is the test-only `blk` protocol in
`tests/blk_common/`, run end to end by `tests/blk_frontend.rs`. Read it
first if you want to write a frontend. `examples/blk_target.rs` runs it
as a whole target in one process: `cargo run --example blk_target`.

### 5.2 The teardown model

[`src/queue/Teardown.model/`](../src/queue/Teardown.model/Teardown.tla)
extends the slot model of §1.1 with the send list, the send loop, a
`lease_await` that parks on a full pool, and the steps of
`Queue::shutdown`. TLC tries every interleaving for 2 slots and a pool of
1 page, with a transport that follows this section: it stops intake before
`shutdown`, and its send loop returns only with nothing in flight (the
contract of `Queue::spawn_sender`, taken as given).

| Checked | Assumed besides |
|---------|-----------------|
| slot memory is freed only when no slot is executing and the send loop has returned | nothing: `exec` or a send may never end, the send loop may give up or panic, and any wait may run out of budget |
| `SendList::next` yields `None` only when the list is closed and empty | nothing |
| once the pool is closed, no lease is parked | nothing |
| `shutdown` ends, by the drain or by the leak | its future is polled and its timers fire |
| `shutdown` ends by the drain | also: `exec` returns, the send loop does not panic, and a send ends after `Abort`, all within the budgets |
| the rows of §1.1, except the last | nothing |
| the last row of §1.1: a parked `await_tag` is woken | no shutdown, `exec` returns, and every send completes |

The first five rows have a broken variant each, in `TeardownBroken.tla`.
Those of §1.1 are in the slot model. Its two rows for a misbehaving
transport say little here, where no call is ever refused.

Not every reply is sent. A slot that is still Ready when the first wait of
`shutdown` ends, or still Executing when that wait runs out of budget, can
push its reply after the send loop saw `None`. The reply stays in the list,
and teardown is clean all the same if the slot ends within the second wait.
No memory is in use then. A send loop that gives up leaves replies, too.

The send loop of the model has one reply in hand at a time. `StreamSender`
batches, and drains after `None`. The model also leaves out a transport
without a send task (RDMA), a queue or a `shutdown` future that is dropped,
the poison hook, the order in which the arena is released, leases taken by
the recv path, and time. No trace of the code is replayed against it, as
§1.1 does for the slots: only the quoted Rust lines tie it to the code.
All limits are at the top of `Teardown.tla`.

## 6. RDMA verbs/CM layer (`iotgt::rdma`, feature `rdma`)

| Submodule | Job |
|-----------|-----|
| `cm` | connection manager channel and identifiers |
| `listener` | `RdmaListener<A: CmAdmit>`: accepts or rejects connect requests |
| `cq` | completion queue reaping, driven by the reactor |
| `wr` | `wr_id` encoding, work request posting |
| `stats` | work request counters |
| `verbs` | loopback helpers for tests (`test-helpers`) |

`CmAdmit` is the protocol's rule: it parses a connect request's private
data, and returns either the protocol's request or the reject data.

**Who owns a connection.** `RdmaListener::accept` returns an `RdmaRaw`:
the connection's cm_id (`Identifier`), the admitted request and a `stop`
signal.

| Topic | Behavior |
|-------|----------|
| Lifetime | the transport owns the cm_id. Dropping its last `Identifier` closes the connection: a request not yet accepted is rejected, an established connection is disconnected. The listener keeps only a weak handle |
| `stop` | the listener fires it when an event ends the connection: `Disconnected`, `Rejected` (the host rejected the target's reply, or gave up), `Unreachable`, `ConnectError`, `DeviceRemoval`. The queue's reap loop ends on it; a transport that waits for its host before that loop has to watch `stop` there too |
| What `stop` does not cover | a host that takes the target's reply and never answers. `Unreachable` comes only after the kernel's retries, about 17 minutes on soft-RoCE. A transport that waits for its host after `accept` needs its own deadline |
| Event order | the listener acks an event before it looks the connection up: `rdma_destroy_id` waits until every event of its id is acked |

**Which crates, and why.**

| Crate | Used for | Note |
|-------|----------|------|
| [`sideway`](https://github.com/RDMA-Rust/sideway) (pinned `=0.4.3`) | verbs: device, PD, MR, CQ, completion channel, RC QP | links the system rdma-core through pkg-config |
| `rdma-mummy-sys` | librdmacm calls and CQ-event calls (`req_notify`, `get_cq_event`, `ack`) | sideway's own FFI layer, so the types match |
| `ibverbs-sys`, `rdma-sys` | not used | neither builds on the dev boxes |

The `rdma` API takes and returns types from both crates, so
`iotgt::rdma` re-exports them as `iotgt::rdma::sideway` and
`iotgt::rdma::rdma_mummy_sys`. A frontend names those types through
these paths and needs no dependency of its own, so its versions always
match iotgt's. Because of the exact pin, a new `sideway` version is a
breaking `iotgt` release.

`cm` calls librdmacm directly because sideway's CM API cannot read
connect-request private data, reply with private data, or reject. `cm`
copies sideway's names, so it can move back when sideway gains those
calls.

| Raw seam | Where |
|----------|-------|
| cm_id `ibv_context` → sideway `DeviceContext` (a layout-checked transmute; the reason for the exact pin) | `Identifier::get_device_context()` |
| CM QP attributes: `rdma_init_qp_attr`, applied with raw `ibv_modify_qp` | `get_qp_attr` |
| `SEND_WITH_INV`, when the protocol asks for remote invalidation | `iotgt::rdma::wr::wr_send_with_inv` |

How `iotgt-nvme` drives this layer is in its
[`nvme-rdma.md`](https://github.com/io-target/iotgt-nvme/blob/main/docs/nvme-rdma.md).

## 7. Backend trait

`iotgt::engine::backend::Backend` is the storage interface. It is `Send + Sync`,
and its IO methods return `impl Future`.

| Method | Purpose |
|--------|---------|
| `block_shift()`, `nr_blocks()` | block size and capacity |
| `topology()` | physical block, `io_min`, `io_opt`, discard granularity |
| `read`, `write` | one buffer |
| `read_segs`, `write_segs` | several pool segments. `unsafe`: the caller keeps the buffers valid until completion or, if the future is dropped early, until queue teardown has drained. `buf_index` selects `_FIXED` operations. Default: one `read` / `write` per segment |
| `flush`, `discard`, `write_zeroes` | as named. `discard` defaults to an accepted no-op |

**The trait is open.** Nothing in `engine`, `queue` or `harness` names a
backend type. The frontend owns its backends and calls them from its
slot tasks.

**Dispatch is by enum.** The trait is not dyn-compatible, because the IO
methods return `impl Future`. `AnyBackend` is the enum of built-in kinds.
A frontend with its own backend wraps `AnyBackend` in its own enum and
forwards every method (`examples/custom_backend.rs`).

| Built-in backend | Use |
|------------------|-----|
| `Null` | discards writes, returns zeros; for benchmarks |
| `Memory` | tests |
| `File` | regular files and block devices, one implementation |

All disk operations run on the owning queue thread's ring. `File`
details:

| Topic | As built |
|-------|----------|
| IO | `READV` / `WRITEV` (`_FIXED` for registered-pool leases), one iovec per segment |
| Direct IO | one fd opened `O_DIRECT`, decided at open. With the receive ring off: kept whenever the open succeeds. With it on: only if the `STATX_DIOALIGN` memory alignment is ≤ 4 bytes |
| Fallback | buffered with `RWF_DONTCACHE`, then plain buffered (tmpfs, kernels before 6.14) |
| Block size | block device: `BLKSSZGET`. File: `STATX_DIOALIGN` offset alignment, else `st_blksize` up to 4 KiB. Minimum 512 bytes |
| Topology | block device: `BLKPBSZGET`, `BLKIOMIN`, `BLKIOOPT`, sysfs discard granularity |
| Flush | `FSYNC` |
| Discard | punch-hole (file), `BLOCK_URING_CMD_DISCARD` (block device) |
| Write zeroes | `FALLOCATE` zero-range chain |

There is no IOPOLL: a polled ring cannot carry socket operations.

## 8. Buffer strategy

Each queue has one buffer pool, `BufPool`
([`pool.rs`](../src/engine/pool.rs)).

| Property | Value |
|----------|-------|
| Size | `TargetConfig::queue_buf_bytes`, default 8 MiB (`DEFAULT_POOL_MB`) |
| Page | 4 KiB |
| One lease | exactly the command's size, at most 128 KiB (`MAX_TRANSFER_BYTES`) |
| Shape | one contiguous run if it fits, else up to 32 runs (`MAX_SEGS`) |
| Held until | `release_tag` |
| Registered as | an io_uring fixed buffer, and a memory region on RDMA |

The pool is smaller than depth × maximum transfer on purpose. When it is
full, a command waits. Three ways to lease:

| Call | When the pool is full |
|------|-----------------------|
| `lease_await` | waits for pages (fails once teardown closes the pool) |
| `lease_or_owned` | falls back to a heap buffer; never blocks the recv loop |
| `try_lease` | returns at once; the caller parks the command |

Which call each command uses is the frontend's choice.

| Related | Where |
|---------|-------|
| Receive buffers (scratch, direct-to-slot, provided-buffer ring) | [`stream-reader.md`](stream-reader.md) |
| Send (gather `SENDMSG`, `SENDMSG_ZC`) | [`stream-sender.md`](stream-sender.md) |
| Not built yet | zero-copy receive (zcrx), bundles, an IOPOLL ring |

## 9. Control plane

The control socket is how an operator talks to a running target.

| Property | Value |
|----------|-------|
| Kind | Unix socket, one JSON object per line |
| Path | `TargetConfig::control_socket`; `None` = no socket |
| Access | owner only (mode 0600). A live socket already at the path is refused |
| Client | `iotgt::harness::client::ctl_request`: send one line, return the reply |

| Operation | Handled by | Effect |
|-----------|------------|--------|
| `GET_STATS` | the library | per-thread snapshot; optional `clear` |
| anything else | the protocol's `CtlOps::handle` | protocol-defined. An unknown one is answered `bad request: unknown op '<op>'` |

What `GET_STATS` returns:

| Field | Meaning |
|-------|---------|
| `threads` | one snapshot per queue thread. A dead thread's entry is `{"error": "thread unresponsive"}` |
| per thread, per queue | the queue id (`qid`) and the owner id under the transport's `OWNER_KEY` |
| per thread `fixed_bufs_free` | free io_uring fixed-buffer registrations; `null` while the pool is down |
| `leaked_connections` | connections leaked since start; never cleared |
| extra fields | added by the protocol through `CtlOps::stats_extra`. `threads` and `leaked_connections` are reserved names |

**Stats use no shared counters.** `QueueStats` and `ReactorStats` are
`Cell`s written only by their own thread. `GET_STATS` mails a request to
each queue thread (500 ms timeout each). Each thread snapshots, then
clears if asked.

**Several ports.** `iotgt::harness::fork_per_port` forks one process per
port beyond the first; the caller keeps the first. It must run before any thread exists, and returns an error
otherwise. Each child dies with its parent (`PDEATHSIG`).

## 10. CPU affinity and NUMA

Controlled by `TargetConfig::pin_threads`.

| Step | What happens |
|------|--------------|
| 1. Group | `spread_cpus` (`iotgt::cpus`) splits all possible CPUs into N even groups by NUMA node, cluster and SMT sibling |
| 2. Pin | each IO thread gets one group and pins to its first online CPU |
| 3. Report | each group reaches the protocol's control operations as a kernel cpulist, so NIC interrupts can be steered to match |
| 4. Fallback | no online CPU or no sysfs: the thread runs unpinned, with a warning |

- The grouping gives the same locality as the kernel's managed-IRQ
  spreading, but is not bit-identical.
- With a fixed `Route::Io(n)` mapping, a host's per-CPU queues meet
  matching target cores.
- Memory is first-touch on the owning thread.
- `spread_cpus` is a pure function of a `CpuTopology`. Only
  `CpuTopology::from_sysfs()` reads sysfs.

## 11. Testing strategy

| Layer | What |
|-------|------|
| Unit | per module (`cargo test`) |
| Models | `testing/tlc.sh`: TLC on the TLA+ models beside the code (§1.1, §4.1, §5.2), on the traces of `tests/slotq_trace.rs` (§1.1), and on those of `iotgt-io/tests/uring_drop_stress.rs` (§4.1). Needs `java`, `cargo` and io_uring, and `curl` for the first run. CI runs it |
| Layering | the module table of §3 (`tests/layering.rs`); CI builds every feature combination without warnings |
| Proofs | `scripts/verus.sh` and `scripts/verus.sh rdma` (§11.1) |
| Reactor | `iotgt-io/tests/`, including `uring_drop_stress.rs`; `tests/uring_register_error.rs` and `tests/uring_rlimit.rs` |
| Queue, stream, backend | `tests/queue_lifecycle.rs`, `tests/stream_reader.rs`, `tests/stream_sender_fallback.rs`, `tests/backend_file_backend.rs`, `tests/backend_fd_reuse.rs` |
| Frontend | `tests/blk_frontend.rs`: the `blk` protocol end to end, with no NVMe code |
| RDMA | `rxe_` loopback tests: need an rxe device, and `IOTGT_RXE_IP` (its netdev's IP) for the CM ones; otherwise they skip. CI sets both up when the runner has `rdma_rxe`. `iotgt-nvme`'s [`testing/run_rdma_loopback.sh`](https://github.com/io-target/iotgt-nvme/blob/main/testing/run_rdma_loopback.sh) runs them in a VM when `IOTGT_RDMA_TEST_BIN` names this library's test binary |

The library has no VM suite of its own yet. [`testing/`](../testing/README.md)
holds a copy of the VM runner for when it does.

### 11.1 Proofs

[Verus](https://github.com/verus-lang/verus) checks the contract of a
function against the body that ships, for every input. A build without
the internal feature `verify` contains nothing of it and does not depend
on `vstd`, the library of Verus.

| Proven | Contract |
|--------|----------|
| `range_fits` in `engine/backend.rs`, the check behind `Backend::check_range` | true exactly when `slba + nlb <= nr_blocks`, as a sum that cannot wrap. No overflow, no panic |
| `insert_run` in `engine/pool.rs`, which puts a freed run back into the pool's free list | for a list that holds the run-list invariant and a run that shares no page with it: the new list is the old one with the run in its sorted place, made one run with each neighbour it touches. So the invariant holds again, the free pages are the old ones plus the pages of the run, and the total of the runs went up by them. No overflow, no panic |
| `first_fit` in `engine/pool.rs` | the index of the first run with `pages` pages or more; `None` exactly when no run has them |
| `take_run` in `engine/pool.rs`, a lease in one piece and the send arena | the front of the first run that fits, as a take (below). `None` exactly when no run fits, and then the list is unchanged. No overflow, no panic |
| `take_scattered` in `engine/pool.rs`, a lease in several pieces | 1 to `MAX_SEGS` runs from the front of the list, the last one maybe in part, as a take (below). `None` exactly when the first `MAX_SEGS` runs have too few pages, and then the list is unchanged. No overflow, no index out of bounds, no panic |
| `first_from` in `engine/pool.rs`, with its key function `start_of` | the index of the first run that starts at `start` or later, for a list sorted by start |
| `WrId::encode` in `rdma/wr.rs` | the class byte (1 to 4) from bit 40 on, the tag in the low 32 bits; unpacking that gives back the same class and tag, for all of them |
| `WrId::decode`, `WrKind::from_id` | the class of bits 40..48, and for `decode` the tag of the low 32 bits; `None` exactly when the class byte is not 1 to 4. The other bits, which `encode` leaves zero, are ignored |
| `split_even` in `cpus/spread.rs`, the group quotas of one node | for every `n`: `k` parts that sum to `n` (if `k > 0`), differ by at most one, the larger ones first. No arithmetic overflow, no division by zero |
| `apportion` in `cpus/spread.rs`, the group seats of each node | for at least as many seats as nodes, a positive total weight, and spare seats times total weight within `usize`: one count per node, each at least 1, and they sum to `seats`. No arithmetic overflow, no division by zero, no index out of bounds |
| `spread_cpus` and `pack_whole_nodes` in `cpus/spread.rs` | exactly `ngroups` groups. For `spread_cpus`, group count times node count times the CPU numbers that the possible mask has room for must fit in a `usize`; it then keeps the preconditions of all that it calls. No overflow, no index out of bounds, no panic. Not which CPUs a group gets |
| `fill_order` and `pack_node` in `cpus/spread.rs` | for a bounded node (below): `pack_node` returns `seats` groups. In both no overflow, no index out of bounds, no panic: the quotas always have room for the next CPU. Not which CPUs a group gets |
| `CpuSet::set`, `clear` in `cpus/cpuset.rs` | for every set and every CPU number: afterwards that CPU is in the set (`set`) or not in it (`clear`), and every other CPU as before. Both keep a set bounded (below), `set` for a CPU number up to `usize::MAX - 64`. No arithmetic overflow, no index out of bounds, no panic |
| `CpuSet::test` | true exactly when the CPU is in the set; no panic |
| `CpuSet::is_empty` | true exactly when every word is zero |
| `CpuSet::and` | the result has no more room than either set, so it is bounded (below) if one of them is. Not which CPUs it holds |
| `CpuSet::new`, `or`, `andnot`, `intersects`, `Display::fmt` with its helper `write_run`, and `Debug::fmt` in `cpus/cpuset.rs` | for every set and every CPU number: no arithmetic overflow, no index out of bounds, no panic. `new` gives a bounded set (below); `or` and `andnot` keep a set bounded. Nothing else is said about the result |
| `CpuSet::weight` | for a bounded set (below): no more than the set has room for, and zero exactly when `is_empty`. No arithmetic overflow. Not that it is the number of CPUs |
| `CpuSet::iter`, `first` and `last` in `cpus/cpuset.rs` | for a bounded set (below): no arithmetic overflow, no panic. The walk of `iter` comes to an end, and a CPU that `iter`, `first` or `last` gives is at most `usize::MAX - 64`, so it can be added to a set that stays bounded. Not said: which CPUs come, and in which order |
| `CpuSet::next_from`, `after`, the steps by which `Display::fmt` walks | the CPU returned, if there is one, is `from` or higher, or above `cpu`. So the walk ends, and `hi + 1` cannot overflow, for every set: a trait method cannot ask for a bounded one, as `iter` does. Not that the CPU is in the set, nor that none was skipped |
| `from_iter` of `CpuSet` in `cpus/cpuset.rs` | a bare one, for every iterator: no arithmetic overflow, no index out of bounds, no panic of its own. Nothing is said about the set, not even that it is bounded |
| `next_piece` in `engine/pool.rs`, the walk behind `SlotData::write_at` and `SlotData::for_each_seg` | a piece is not empty, lies inside one segment, and is exactly the next bytes of the range. So the pieces up to `None` are the range, each byte once and in order; a loop in the proof file shows it for every buffer and range. `None` comes when no byte of what is left lies in the buffer: what is left then is the part past the end. No overflow, no panic |

**Modules proved whole.** `scripts/verus.sh` lists them, as directories.
There, every `fn` outside `#[cfg(test)]` modules and proof files, also one in
a trait impl or in another function, needs one of three things in the comments
and attributes directly above it. Without one the run fails and names it. So
does a contract next to a `cfg`, with which Verus might not read the function.

| Term | Meaning |
|------|---------|
| Proved whole | a module in which every function has a contract, a model marker or a trusted entry |
| Bare contract | a `verus_spec` line without `requires` or `ensures`: the body has no panic and no overflow. It counts as a contract |
| Model marker | `// MODEL: <Model>.<Action>`: a TLA+ model covers the function. The `.tla` file of the model must define that name, and the model must have a trace replay |
| Trusted entry | `// TRUSTED: <why>`: nothing is proven, and a contract next to it is assumed. That a unit test runs the function is left to review |

The run prints the count of each. So far there is one module:

```text
src/cpus: 25 contracts, 0 model, 8 trusted
```

What is trusted there parses text or calls the OS. There is no other list of
trusted functions: `grep -rn 'TRUSTED:' src` finds them, and the assumptions
in the proof files.

The **run-list invariant** is `run_list` in `engine/pool/proof.rs`: no run
is empty or reaches past the pool, and each ends before the next one
starts, with at least one page between them. So the runs are sorted, do not
overlap, and do not touch.

A **take** is `taken` in the same file, for a request of at least one page
and a list that holds the invariant:

- the lease has exactly the pages asked for, in runs that share no page;
- every page of the lease was free;
- the free pages are the old ones without the lease;
- the total of the runs went down by the pages of the lease;
- the invariant holds again.

So a lease shares no page with any lease still held, nor with the send arena,
which is a take that never comes back. Proof tests show this for every list,
and that the free pages and the total are what they were before a take once
all its runs went through `insert_run`.

A `CpuSet` is **bounded** (`bounded` in `cpus/cpuset/proof.rs`) if it has no
word past the one of CPU `usize::MAX - 64`. The number of its bits then fits in
a `usize`. On a 64-bit machine only a set of 2^61 bytes or more is not bounded;
nothing checks for it.

A proven function walks a `CpuSet` with a `for` over `iter`. The loop needs
the invariant `CpuSet::walking` of the same file:
`#[cfg_attr(verus_only, vstd::prelude::verus_spec(it => invariant CpuSet::walking(it)))]`.
A loop knows only its invariants, and `iter` hides the type of its iterator:
without the line, Verus forgets inside the loop that the iterator keeps the laws
of `vstd`. A proof test copies a set this way, and shows that the copy is
bounded.

A trait method cannot walk this way, nor can a function that it calls: Verus
then checks `iter` before it knows that the closure in it is an `FnMut`, and the
proof of `iter` fails. So `Display::fmt` walks with `next_from` and `after`.

Not proven: that `check_range` turns `false` into `OutOfRange` (one `if`;
Verus cannot read the trait), that a backend calls it, and a backend's own
`check_range`; that a posted id comes from `encode` and a completion goes
through `decode`, and that the HCA returns the id it was given.

Not proven about the pool: its methods, because Verus cannot read `Cell` and
`RefCell`. `new` starts with one run of all pages, and only the proven
functions change the list. By review only: `alloc` and `reserve_arena` ask for
at least one page, and move the counter by the pages they took; `alloc` turns
each run of a lease into its segment; and `free_segs` turns each segment of a
lease back into its run, gives it to `insert_run` once, and moves the counter
by its pages. A unit test compares the counter with the runs.

Not proven about the grouping: that `apportion` follows the weights (the
largest remainder first is only tested); that the groups are disjoint, cover
every possible CPU and respect the nodes, which unit tests check; and that the
harness, which Verus does not read, keeps the precondition of `spread_cpus`.
Only an IO thread count of about 2^64 divided by nodes times CPUs breaks it: a
sum or product may then overflow, and nothing checks for it.

Not proven about `CpuSet`: what the table leaves out, which only unit tests
check, and for `Debug::fmt` nothing does; that the iterator given to
`from_iter` ends; and that there is memory for the words: `set` makes the set
as long as the CPU number asks for. `from_cpulist` is a trusted entry.

Not proven about slot data: the two loops around `next_piece`, which are to
hand each piece on once, as it is, until `None`; the pointer operations in
them; that a range past the end panics in a debug build only; and that the
segments of a `SlotData` are valid memory, do not overlap and add up to its
`len()`.

Trusted: Verus, its solver Z3, `vstd` with its contracts for the std
functions that the proven bodies call, and rustc. Verus runs on a Rust of
its own, not the one that builds a release. This crate adds three
assumptions about std in `cpus/spread/proof.rs`: what the type `Reverse`
is, that `Reverse<usize>` has a total order (`sort_by_key` asks for one), and
that `usize::from(bool)` gives 0 or 1. It adds two in
`cpus/cpuset/proof.rs`, for `CpuSet::test`, and for `Debug::fmt` and
`write_run`, the helper of `Display::fmt`: that
`Option::is_some_and` does not panic if its closure may be called with the
value, and answers what the closure answers, or `false` for `None`; and that
`Formatter::write_fmt` does not panic, nor any `Display` or `Debug` that it
runs, nor the writer behind the `Formatter`. It adds one in
`engine/pool/proof.rs`: what std documents for `binary_search_by_key` on a
sorted slice. It also adds
three declarations, marked `// TRUSTED:` in the same file: they show Verus the
fields of `Seg`, `Left` and `Run`, and assume nothing about the values. The
contract of `insert_run` also asks for a list of fewer than `usize::MAX` runs,
which every `Vec` of runs has.

A contract is one attribute line on the function; its text, the lemmas and
the proof tests are in a proof file next to it (`engine/backend/proof.rs`,
`engine/pool/proof.rs`, `rdma/wr/proof.rs`, `cpus/spread/proof.rs`,
`cpus/cpuset/proof.rs`). A loop carries its invariant, and a closure its
contract, in the same kind of line, but under `verus_only`, which only Verus
sets:
`#[cfg_attr(verus_only, vstd::prelude::verus_spec(..))]`. A `for` loop in a
proven function needs the line even without an invariant, then a bare one. A
proof test calls the function and states one answer, which must follow from
the contract alone. Its twin states the wrong answer.

Verus reads a type, a trait impl, and a function without `self` in an impl
whose contract names its result (`verus_spec(r => ..)`), only under a line
`#[cfg_attr(feature = "verify", vstd::prelude::verus_verify)]`; for a
type, a declaration in the proof file does too, as for `Seg` and `Left`. Each
function of such an impl needs a `verus_spec` line, a bare one if it has no
contract, so `CpuSet::from_cpulist`, which Verus cannot read, has an impl of
its own. A constant that a contract or a proven body names needs the line, too,
as `MAX_SEGS`. Where a contract does not follow by itself, the body may call a
lemma of the proof file, `vstd::prelude::proof!(proof::<lemma>(..));`, directly
under `#[cfg(feature = "verify")]`. No build has code for the call.

The contract of a public function cannot name a private field, such as the
words of `CpuSet`. It names a `closed` spec function of the proof file instead,
there `has` (this CPU is in the set), and a lemma tells the bodies what that
means in terms of the field.

`scripts/verus.sh` needs the release that `scripts/verus.env` names, and
no rdma-core: default features are off. `scripts/verus.sh rdma` adds the
proofs in `src/rdma`, and needs rdma-core. Each passes only if

1. the trust gate holds: in a module proved whole every function has a
   contract, a model marker or a trusted entry; there is no
   `assume` or `admit`; every other assumption is in a proof file, with a
   `// TRUSTED: <why>` comment directly above it; and neither the feature `verify` nor `verus_only`
   changes a body. In shipped code the two marks of a trusted function,
   `verus::trusted` and `verifier::external_body`, pass only directly under
   such a comment, too: with both, a proven function may call it although
   Verus does not read its body. The gate first checks itself, on samples
   that it must refuse. Verus itself refuses an `external_body`,
   `assume_specification` or axiom that is not marked `#[verus::trusted]`;
2. every proof holds;
3. Verus rejects every twin that the run builds.

Left to review: a proof test without a twin, an assumption that a macro of
ours marks as trusted, and a `cfg` in a proven body, of which Verus sees
only one side, or around a module or an `impl`: the gate reads single lines, so a string with a line break or
an escape can hide one. A contract in a module behind another feature than
`rdma` is not checked: such a proof needs a run of its own.

## 12. Milestones

Numbers are shared with `iotgt-nvme`'s milestone table. These are the
library's.

| # | Deliverable | Status |
|---|-------------|--------|
| M0 | workspace + this document | done |
| M1 | reactor, now the crate `iotgt-io` | done (echo: 0.065 syscalls per operation) |
| M11 | transport abstraction: `slotq`, `QueueCore<C>`, the contract of §5 | done |
| M12 | shared send path: `StreamSender` | done |
| M13 | shared receive path: `StreamReader` | done |
| M14 | multi-transport harness: `iotgt::harness`, `Transport` | done |

After M17 the NVMe code moved out to `iotgt-nvme`, and the library
became one crate. The reactor then became a crate of its own, `iotgt-io`,
in the same repository.

## 13. Risks

| Risk | Mitigation |
|------|-----------|
| Reactor orphan or lost wakeup | `uring_drop_stress.rs`; the 1 s park timeout |
| Gaps in the io-uring crate | feature probe (`iotgt_io::probe`) |
| `DEFER_TASKRUN` park subtleties | `iotgt-io/examples/echo.rs` strace probe; non-`Send` handles enforce the mailbox rule |
