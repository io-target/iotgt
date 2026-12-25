---- MODULE Teardown ----
(***************************************************************************)
(* What sits around the slots of ../../engine/Slotq.model in a running     *)
(* queue, and how it ends: the send list (`SendList`, ../../engine/        *)
(* slotq.rs) and the send loop that drains it, waiting for pool pages      *)
(* (`BufPool::alloc_await`, ../../engine/pool.rs), the slot task           *)
(* (`slot_loop`, ../slots.rs) and `Queue::shutdown` (../teardown.rs).      *)
(*                                                                         *)
(* It extends Slotq: the slots, their tasks and the recv path are the      *)
(* actions of that model, with a transport that follows the contract. As   *)
(* there, one action is one step of the one thread. `shutdown` is split    *)
(* between its calls, also where the code has no await. That only adds     *)
(* interleavings. Its final check and the release stay one step.           *)
(* `\* src:` and `\* synth:` mean what they mean in Slotq.                 *)
(*                                                                         *)
(* Three specs:                                                            *)
(*   TSpec        anything may go wrong: `exec` never returns, a send      *)
(*                never completes, the sender gives up or panics, a wait   *)
(*                runs out of budget at any moment. Only `shutdown` itself *)
(*                is sure to go on: it is polled and its timers fire.      *)
(*   HealthySpec  `exec` returns, the sender does not panic and ends its   *)
(*                send at the latest after Abort, and all of that happens  *)
(*                within the budgets. A send may still fail.               *)
(*   SteadySpec   no shutdown, `exec` returns, and every send completes.   *)
(*                                                                         *)
(* Left out:                                                               *)
(*   - the shortcuts to a leak or a release: a queue dropped without       *)
(*     `shutdown`, a `shutdown` future dropped before it ends              *)
(*   - a transport without a sender task (RDMA)                            *)
(*   - how `StreamSender` (../../stream/mod.rs) batches: here the send     *)
(*     loop has one reply in hand, takes the next one after releasing it,  *)
(*     and returns as soon as it sees None                                 *)
(*   - the poison hook, and the order in which the arena is released       *)
(*   - a lease taken by the recv path, and one of more than one page       *)
(*   - a ring that cannot take a timer: like a budget that runs out at     *)
(*     once, but without the Abort                                         *)
(*   - time: a budget is a wait that may end early, and Signal does        *)
(*     nothing that a send could not do by itself                          *)
(*                                                                         *)
(* Limits:                                                                 *)
(*   - TLC checks the few slots and pages of the .cfg files, no more.      *)
(*   - Nothing replays the Rust against the model. The quoted lines are    *)
(*     the only link, so change both together.                             *)
(*   - A sender that returned has nothing in flight. That is the contract  *)
(*     of `Queue::spawn_sender`, assumed here and not checked.             *)
(*   - A reply pushed after the sender saw the end of the list is never    *)
(*     sent. A slot that is still Ready when the first wait passes can do  *)
(*     that, and one still Executing when it runs out of budget. Teardown  *)
(*     is clean all the same if the slot then ends in time: the reply is   *)
(*     lost, but no memory is in use. A sender that gives up leaves        *)
(*     replies, too.                                                       *)
(***************************************************************************)
EXTENDS Slotq

CONSTANTS Pages   \* synth: the pages of the pool; each lease takes one

VARIABLES
  work,        \* src: work: RefCell<VecDeque<W>>,
  sendWaker,   \* src: waker: Cell<Option<Waker>>,
  sendClosed,  \* src: closed: Cell<bool>,
  sender,      \* synth: the send loop is about to "poll" the list, "parked" there or "sending";
               \*        or it has "ended" (saw None), "failed" (returned early) or "panicked"
  cur,         \* synth: the tag whose reply the send loop took and has not released, or NSlots
  freePages,   \* src: free_pages: Cell<u32>,
  held,        \* synth: slot t holds a lease
  poolClosed,  \* src: closed: Cell<bool>,
  ex,          \* synth: exec of slot t is "idle", in "lease" (to poll alloc_await), "leaseParked"
               \*        there (its waker is in `waiters`), or in "run" (all the rest of exec)
  td,          \* synth: where shutdown is: "idle" (not called), "q1" (first wait), "close",
               \*        "signal", "grace", "rest" (last wait), and then "clean" or "leaked"
  unwedge      \* synth: the last unwedge call: "none", "signal" or "abort"

tvars == <<work, sendWaker, sendClosed, sender, cur, freePages, held, poolClosed, ex, td, unwedge>>
all == <<vars, tvars>>

TInit ==
  /\ Init
  /\ work = <<>>                        \* src: work: RefCell::new(VecDeque::with_capacity(usize::from(nslots) * 2)),
  /\ sendWaker = FALSE                  \* src: waker: Cell::new(None),
  /\ sendClosed = FALSE                 \* src: closed: Cell::new(false),
  /\ sender = "poll"                    \* synth: nothing has run yet
  /\ cur = NSlots                       \* synth: nothing is being sent
  /\ freePages = Pages                  \* src: free_pages: Cell::new(npages),
  /\ held = [t \in Tags |-> FALSE]      \* src: data: RefCell::new(SlotData::empty()),
  /\ poolClosed = FALSE                 \* src: closed: Cell::new(false),
  /\ ex = [t \in Tags |-> "idle"]       \* synth: nothing has run yet
  /\ td = "idle"                        \* synth: nothing has run yet
  /\ unwedge = "none"                   \* synth: nothing has run yet

\* synth: a step that is no call into the slots
Quiet == call' = NoCall /\ UNCHANGED <<core, tagWaiter, violation, recv, pc, books>>

(***************************************************************************)
(* The send list and the pool                                              *)
(***************************************************************************)

\* Sender::running()
SenderRunning == sender \in {"poll", "parked", "sending"}
Drained == executing = 0 /\ ~SenderRunning   \* src: self.core.slots().executing() == 0 && !self.sender.running()

\* The doorbell of the send loop.
WakeSender ==
  /\ sendWaker' = FALSE   \* src: if let Some(waker) = self.waker.take() {
  /\ sender' = IF sendWaker /\ sender = "parked" THEN "poll" ELSE sender   \* src: waker.wake();

\* SendList::push for the tag that this step gave to the send path, if any.
Push ==
  IF tx' \subseteq tx
  THEN UNCHANGED <<work, sendWaker, sender>>
  ELSE /\ work' = Append(work, CHOOSE t \in tx' \ tx : TRUE)   \* src: self.work.borrow_mut().push_back(work);
       /\ WakeSender

\* Everyone parked in alloc_await is woken, by a free and by close, and polls again.
WakeLeases == [t \in Tags |-> IF ex[t] = "leaseParked" THEN "lease" ELSE ex[t]]   \* src: w.wake();

(***************************************************************************)
(* The recv path and the slot tasks                                        *)
(***************************************************************************)

\* The caller stops intake before it calls shutdown.
TRecv ==
  /\ td = "idle"
  /\ RecvStep
  /\ Push
  /\ UNCHANGED <<sendClosed, cur, freePages, held, poolClosed, ex, td, unwedge>>

\* One poll of await_command. A command it returns needs a pool buffer, or not.
TSlotPoll(t) ==
  /\ SlotPoll(t)
  /\ UNCHANGED books
  /\ \E e \in {"lease", "run"} :
       ex' = IF pc'[t] = "exec" THEN [ex EXCEPT ![t] = e] ELSE ex
  /\ UNCHANGED <<work, sendWaker, sendClosed, sender, cur, freePages, held, poolClosed, td, unwedge>>

\* One poll of alloc_await, inside exec.
LeasePoll(t) ==
  /\ ex[t] = "lease"
  /\ IF freePages > 0   \* src: Some(d) => Poll::Ready(Some(d)),
     THEN /\ freePages' = freePages - 1           \* src: self.free_pages.set(self.free_pages.get() - pages);
          /\ held' = [held EXCEPT ![t] = TRUE]   \* src: self.slot(tag).set_data(data);
          /\ ex' = [ex EXCEPT ![t] = "run"]
     ELSE /\ ex' = [ex EXCEPT ![t] = IF poolClosed
                                     THEN "run"            \* src: None if self.closed.get() => Poll::Ready(None),
                                     ELSE "leaseParked"]   \* src: self.waiters.borrow_mut().push(cx.waker().clone());
          /\ UNCHANGED <<freePages, held>>
  /\ Quiet
  /\ UNCHANGED <<work, sendWaker, sendClosed, sender, cur, poolClosed, td, unwedge>>

\* exec has returned. An exec that hangs or panics is one that never takes this step.
TSlotRespond(t) ==
  /\ ex[t] = "run"
  /\ SlotRespond(t)
  /\ tx' = tx \cup Moved("Executing", "Responding")
  /\ UNCHANGED rx
  /\ Push                            \* src: send.push(work);
  /\ ex' = [ex EXCEPT ![t] = "idle"]
  /\ UNCHANGED <<sendClosed, cur, freePages, held, poolClosed, td, unwedge>>

TSlot(t) == TSlotPoll(t) \/ LeasePoll(t) \/ TSlotRespond(t)

(***************************************************************************)
(* The transport's send loop                                               *)
(***************************************************************************)

\* One poll of SendList::next.
SenderPoll ==
  /\ sender = "poll"
  /\ IF work # <<>>
     THEN /\ work' = Tail(work)   \* src: if let Some(work) = self.work.borrow_mut().pop_front() {
          /\ cur' = Head(work)
          /\ sender' = "sending"
          /\ UNCHANGED sendWaker
     ELSE /\ IF sendClosed               \* src: if self.closed.get() {
             THEN /\ sender' = "ended"    \* src: return Poll::Ready(None);
                  /\ UNCHANGED sendWaker
             ELSE /\ sendWaker' = TRUE    \* src: self.waker.set(Some(cx.waker().clone()));
                  /\ sender' = "parked"   \* src: Poll::Pending
          /\ UNCHANGED <<work, cur>>
  /\ Quiet
  /\ UNCHANGED <<sendClosed, freePages, held, poolClosed, ex, td, unwedge>>

\* The send has completed: release_tag, which first returns the lease to the pool.
SendOk ==
  /\ sender = "sending"
  /\ SendStep(cur)
  /\ sender' = "poll"
  /\ cur' = NSlots
  /\ held' = [held EXCEPT ![cur] = FALSE]   \* src: slot.release_data();
  /\ IF held[cur]
     THEN /\ freePages' = freePages + 1   \* src: self.free_pages.set(self.free_pages.get() + freed);
          /\ ex' = WakeLeases
     ELSE UNCHANGED <<freePages, ex>>
  /\ UNCHANGED <<work, sendWaker, sendClosed, poolClosed, td, unwedge>>

\* The send loop returns without draining the list: a send failed, by itself or by unwedge.
SendFail ==
  /\ SenderRunning
  /\ sender' = "failed"
  /\ Quiet
  /\ UNCHANGED <<work, sendWaker, sendClosed, cur, freePages, held, poolClosed, ex, td, unwedge>>

\* synth: and it may panic.
SenderPanic ==
  /\ SenderRunning
  /\ sender' = "panicked"
  /\ Quiet
  /\ UNCHANGED <<work, sendWaker, sendClosed, cur, freePages, held, poolClosed, ex, td, unwedge>>

(***************************************************************************)
(* Queue::shutdown                                                         *)
(*                                                                         *)
(* A `patient` wait ends only once its condition holds: it never runs out  *)
(* of budget.                                                              *)
(***************************************************************************)

TdOnly == Quiet /\ UNCHANGED <<work, cur, freePages, held>>

TdStart ==
  /\ td = "idle"
  /\ poolClosed' = TRUE   \* src: this.core.slots().pool().close();
  /\ ex' = WakeLeases
  /\ td' = "q1"
  /\ TdOnly /\ UNCHANGED <<sendWaker, sendClosed, sender, unwedge>>

TdQ1(patient) ==
  /\ td = "q1"
  /\ patient => executing = 0   \* src: quiesce(this.budget, || this.core.slots().executing() == 0).await;
  /\ td' = "close"
  /\ TdOnly /\ UNCHANGED <<sendWaker, sendClosed, sender, unwedge, poolClosed, ex>>

TdClose ==
  /\ td = "close"
  /\ sendClosed' = TRUE   \* src: this.send.close();
  /\ WakeSender
  /\ td' = "signal"
  /\ TdOnly /\ UNCHANGED <<unwedge, poolClosed, ex>>

TdSignal ==
  /\ td = "signal"
  /\ unwedge' = "signal"   \* src: unwedge(Unwedge::Signal);
  /\ td' = "grace"
  /\ TdOnly /\ UNCHANGED <<sendWaker, sendClosed, sender, poolClosed, ex>>

\* The grace is over: everything has drained, or a tenth of the budget has passed.
TdGrace ==
  /\ td = "grace"   \* src: let waited = quiesce(grace, || this.drained()).await;
  /\ unwedge' = IF SenderRunning   \* src: if waited && this.sender.running() {
                THEN "abort"        \* src: unwedge(Unwedge::Abort);
                ELSE unwedge
  /\ td' = "rest"
  /\ TdOnly /\ UNCHANGED <<sendWaker, sendClosed, sender, poolClosed, ex>>

TdFinish(patient) ==
  /\ td = "rest"
  /\ patient => Drained   \* src: quiesce(this.budget - grace, || this.drained()).await;
  /\ td' = IF executing > 0 \/ SenderRunning \/ sender = "panicked"   \* src: if executing > 0 || sender_running || sender_panicked {
           THEN "leaked"   \* src: this.leak();
           ELSE "clean"    \* src: this.release();
  /\ TdOnly /\ UNCHANGED <<sendWaker, sendClosed, sender, unwedge, poolClosed, ex>>

\* A tick of a wait whose condition does not hold yet: without a budget it may tick forever,
\* and TLC must not take that for a deadlock.
TdTick == td \in {"q1", "rest"} /\ UNCHANGED all

Td(patient) == TdStart \/ TdQ1(patient) \/ TdClose \/ TdSignal \/ TdGrace \/ TdFinish(patient)

(***************************************************************************)
(* The three specs                                                         *)
(***************************************************************************)

Over == td \in {"clean", "leaked"}

\* After a clean end nothing moves: the tasks are aborted. After a leak they run on.
Next(patient) ==
  \/ td # "clean" /\ \/ TRecv \/ SenderPoll \/ SendOk \/ SendFail \/ Td(patient)
                     \/ \E t \in Tags : TSlot(t)
  \/ TdTick
  \/ Over /\ UNCHANGED all

TNext == Next(FALSE) \/ (td # "clean" /\ SenderPanic)
TSpec == TInit /\ [][TNext]_all /\ WF_all(Td(FALSE))

\* Abort ends a send, not a wait on the list: a parked send loop needs the wake of close.
HealthyFair ==
  /\ WF_all(Td(TRUE))
  /\ \A t \in Tags : WF_all(td # "clean" /\ TSlot(t))
  /\ WF_all(td # "clean" /\ SenderPoll)
  /\ WF_all(td # "clean" /\ unwedge = "abort" /\ sender = "sending" /\ (SendOk \/ SendFail))
HealthySpec == TInit /\ [][Next(TRUE)]_all /\ HealthyFair

\* What ParkedClaimEnds of the slot model assumes.
SteadyNext == TRecv \/ SenderPoll \/ SendOk \/ \E t \in Tags : TSlot(t)
SteadySpec ==
  /\ TInit /\ [][SteadyNext]_all
  /\ \A t \in Tags : WF_all(TSlot(t))
  /\ WF_all(SenderPoll) /\ WF_all(SendOk)
====
