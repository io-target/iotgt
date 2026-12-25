---- MODULE Slotq ----
(***************************************************************************)
(* The command-slot lifecycle of `SlotArray` (../slotq.rs), with the three *)
(* parties that share one: the recv path, one task per slot                *)
(* (`slot_loop`, ../../queue/slots.rs) and the send path.                  *)
(*                                                                         *)
(* One action is one atomic step of the code. All of it runs on one        *)
(* thread, so a synchronous method is one step, and so is each poll of     *)
(* `await_tag` and `await_command`. Tasks interleave only between steps.   *)
(*                                                                         *)
(* `\* src:` quotes the Rust that a line of the engine or the slot task    *)
(* stands for. `\* synth:` marks what the code has no field for.           *)
(*                                                                         *)
(* Two transports drive the same engine:                                   *)
(*   LegalSpec  follows the contract of docs/architecture.md, section 5.   *)
(*              Its guards read its own books (rx, tx), never the state of *)
(*              a slot, so that it never poisons is a result.              *)
(*   RogueSpec  makes any call in any state, with two exceptions: only the *)
(*              recv task claims tags, and only slot task t polls          *)
(*              await_command(t).                                          *)
(*                                                                         *)
(* Left out:                                                               *)
(*   - the data buffer (data, data_len, recv_offset) and the poison hook   *)
(*   - the send list, waiting for pool pages and teardown: they are in     *)
(*     ../../queue/Teardown.model, which extends this model                *)
(*   - a tag >= nslots: `slot()` panics on it, it is not a refused call    *)
(*                                                                         *)
(* Limits:                                                                 *)
(*   - TLC checks the few slots and commands of the .cfg files, no more.   *)
(*   - The link to the Rust is trace replay: replay/ checks that what      *)
(*     ../../../tests/slotq_trace.rs saw the real SlotArray do is a        *)
(*     behaviour of this model. That covers those traces, no more, and of  *)
(*     the variables only state, executing, violation, the length of free, *)
(*     and who is parked (recv, pc). The quoted lines are the rest, so     *)
(*     change both together.                                               *)
(*   - cmd and activity are here for what a refused call must not touch.   *)
(*     That a slot task gets the command submitted to it is not checked.   *)
(*   - One task claims tags, and it does not drop a parked `await_tag`.    *)
(*   - That a parked claim is woken needs fairness: a woken slot task      *)
(*     runs, `exec` returns, and the send path releases each tag it was    *)
(*     given. Nothing is assumed of the recv path.                         *)
(*   - It also needs a rule of the contract: the recv path does not call   *)
(*     `await_tag` while it holds every tag itself, still Receiving.       *)
(***************************************************************************)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS NSlots, Cmds
Tags == 0 .. NSlots - 1
None == [tag |-> NSlots]    \* synth: no violation; no slot has this tag
NoCall == [op |-> "none"]   \* synth: the last step made no such call

VARIABLES
  state,       \* src: state: Cell<SlotState>,
  cmd,         \* src: cmd: Cell<C>,
  slotWaker,   \* src: waker: Cell<Option<Waker>>,
  free,        \* src: free_tags: RefCell<Vec<u16>>,
  executing,   \* src: executing: Cell<u16>,
  tagWaiter,   \* src: tag_waiter: Cell<Option<Waker>>,
  activity,    \* src: activity: Cell<bool>,
  violation,   \* src: violation: Cell<Option<Violation>>,
  recv,        \* synth: the recv task is in "run", "parked" in await_tag, or "woken" there
  pc,          \* synth: slot task t is in "run" (to poll await_command), "parked" there, or "exec"
  call,        \* synth: the last step's call that needs a slot state, refused or not; or NoCall
  rx,          \* synth: legal transport: tags the recv path claimed and still holds
  tx           \* synth: legal transport: tags whose reply the send path has

core == <<state, cmd, slotWaker, free, executing, activity>>
books == <<rx, tx>>
vars == <<core, tagWaiter, violation, recv, pc, call, books>>

Init ==
  /\ state = [t \in Tags |-> "Free"]             \* src: state: Cell::new(SlotState::Free),
  /\ cmd = [t \in Tags |-> "init"]               \* src: cmd: Cell::new(init),
  /\ slotWaker = [t \in Tags |-> FALSE]          \* src: waker: Cell::new(None),
  /\ free = [i \in 1 .. NSlots |-> NSlots - i]   \* src: (0..nslots).rev().collect();
  /\ executing = 0                               \* src: executing: Cell::new(0),
  /\ tagWaiter = FALSE                           \* src: tag_waiter: Cell::new(None),
  /\ activity = FALSE                            \* src: activity: Cell::new(false),
  /\ violation = None                            \* src: violation: Cell::new(None),
  /\ recv = "run"                                \* synth: nothing has run yet
  /\ pc = [t \in Tags |-> "run"]                 \* synth: nothing has run yet
  /\ call = NoCall                               \* synth: nothing has run yet
  /\ rx = {}                                     \* synth: nothing is claimed
  /\ tx = {}                                     \* synth: nothing is queued

(***************************************************************************)
(* The engine: the methods of SlotArray                                    *)
(***************************************************************************)

WakeTagWaiter ==
  /\ tagWaiter' = FALSE   \* src: if let Some(waker) = self.tag_waiter.take() {
  /\ recv' = IF tagWaiter /\ recv = "parked" THEN "woken" ELSE recv   \* src: waker.wake();

Poison(v) ==
  /\ violation' = IF violation = None   \* src: if self.violation.get().is_none() {
                  THEN v                \* src: self.violation.set(Some(v));
                  ELSE violation
  /\ WakeTagWaiter

\* The failing branch of require().
Refuse(op, t) ==
  /\ Poison([tag |-> t, op |-> op, found |-> state[t]])   \* src: self.poison(Violation { tag, op, found });
  /\ UNCHANGED core

\* claim_tag() with a tag on the freelist.
ClaimTag ==
  LET t == free[Len(free)] IN
  /\ free # <<>>
  /\ call' = [op |-> "claim_tag", tag |-> t]   \* synth
  /\ free' = SubSeq(free, 1, Len(free) - 1)   \* src: let tag = self.free_tags.borrow_mut().pop()?;
  /\ IF state[t] = "Free"                     \* src: if !self.require(tag, SlotState::Free, "claim_tag") {
     THEN /\ state' = [state EXCEPT ![t] = "Receiving"]   \* src: slot.state.set(SlotState::Receiving);
          /\ recv' = "run"                                \* src: Some(tag) => Poll::Ready(Some(tag)),
          /\ UNCHANGED <<tagWaiter, violation>>
     ELSE /\ violation' = IF violation = None
                          THEN [tag |-> t, op |-> "claim_tag", found |-> state[t]] ELSE violation   \* src: self.poison(Violation { tag, op, found });
          /\ tagWaiter' = FALSE   \* src: if let Some(waker) = self.tag_waiter.take() {
          /\ recv' = "run"        \* src: None if self.violation.get().is_some() => Poll::Ready(None),
          /\ UNCHANGED state
  /\ UNCHANGED <<cmd, slotWaker, executing, activity, pc>>

\* claim_tag() called by a recv path that is not parked.
Claim ==
  /\ recv = "run"   \* synth
  /\ \/ ClaimTag
     \/ /\ free = <<>>        \* src: let tag = self.free_tags.borrow_mut().pop()?;
        /\ call' = NoCall     \* synth
        /\ UNCHANGED <<core, tagWaiter, violation, recv, pc>>

\* One poll of await_tag().
AwaitTag ==
  /\ recv \in {"run", "woken"}   \* synth
  /\ IF violation # None         \* src: if self.violation.get().is_some() {
     THEN /\ recv' = "run"       \* src: return Poll::Ready(None);
          /\ call' = NoCall      \* synth
          /\ UNCHANGED <<core, tagWaiter, violation, pc>>
     ELSE \/ ClaimTag            \* src: match self.claim_tag() {
          \/ /\ free = <<>>
             /\ tagWaiter' = TRUE   \* src: self.tag_waiter.set(Some(cx.waker().clone()));
             /\ recv' = "parked"    \* src: Poll::Pending
             /\ call' = NoCall      \* synth
             /\ UNCHANGED <<core, violation, pc>>

Submit(t, c) ==
  /\ call' = [op |-> "submit", tag |-> t]   \* synth
  /\ IF state[t] = "Receiving"   \* src: if !self.require(tag, SlotState::Receiving, "submit") {
     THEN /\ activity' = TRUE                            \* src: self.activity.set(true);
          /\ cmd' = [cmd EXCEPT ![t] = c]                \* src: slot.cmd.set(cmd);
          /\ state' = [state EXCEPT ![t] = "Ready"]      \* src: slot.state.set(SlotState::Ready);
          /\ slotWaker' = [slotWaker EXCEPT ![t] = FALSE]   \* src: if let Some(waker) = slot.waker.take() {
          /\ pc' = IF slotWaker[t] /\ pc[t] = "parked"   \* src: waker.wake();
                   THEN [pc EXCEPT ![t] = "run"] ELSE pc
          /\ UNCHANGED <<free, executing, tagWaiter, violation, recv>>
     ELSE Refuse("submit", t) /\ UNCHANGED pc

StashCmd(t, c) ==
  /\ call' = [op |-> "stash_cmd", tag |-> t]   \* synth
  /\ IF state[t] = "Receiving"   \* src: if !self.require(tag, SlotState::Receiving, "stash_cmd") {
     THEN /\ cmd' = [cmd EXCEPT ![t] = c]   \* src: self.slot(tag).cmd.set(cmd);
          /\ UNCHANGED <<state, slotWaker, free, executing, activity, tagWaiter, violation, recv>>
     ELSE Refuse("stash_cmd", t)
  /\ UNCHANGED pc

RespondReceiving(t) ==
  /\ call' = [op |-> "respond_receiving", tag |-> t]   \* synth
  /\ IF state[t] = "Receiving"   \* src: if !self.require(tag, SlotState::Receiving, "respond_receiving") {
     THEN /\ state' = [state EXCEPT ![t] = "Responding"]   \* src: self.slot(tag).state.set(SlotState::Responding);
          /\ UNCHANGED <<cmd, slotWaker, free, executing, activity, tagWaiter, violation, recv>>
     ELSE Refuse("respond_receiving", t)
  /\ UNCHANGED pc

BeginRespond(t) ==
  /\ call' = [op |-> "begin_respond", tag |-> t]   \* synth
  /\ IF state[t] = "Executing"   \* src: if !self.require(tag, SlotState::Executing, "begin_respond") {
     THEN /\ state' = [state EXCEPT ![t] = "Responding"]   \* src: slot.state.set(SlotState::Responding);
          /\ executing' = executing - 1                    \* src: self.executing.set(self.executing.get() - 1);
          /\ UNCHANGED <<cmd, slotWaker, free, activity, tagWaiter, violation, recv>>
     ELSE Refuse("begin_respond", t)

ReleaseTag(t) ==
  /\ call' = [op |-> "release_tag", tag |-> t]   \* synth
  /\ IF state[t] = "Responding"   \* src: if !self.require(tag, SlotState::Responding, "release_tag") {
     THEN /\ state' = [state EXCEPT ![t] = "Free"]   \* src: slot.state.set(SlotState::Free);
          /\ free' = Append(free, t)                 \* src: self.free_tags.borrow_mut().push(tag);
          /\ WakeTagWaiter
          /\ UNCHANGED <<cmd, slotWaker, executing, activity, violation>>
     ELSE Refuse("release_tag", t)
  /\ UNCHANGED pc

TakeActivity ==
  /\ activity' = FALSE   \* src: self.activity.replace(false)
  /\ call' = NoCall     \* synth
  /\ UNCHANGED <<state, cmd, slotWaker, free, executing, tagWaiter, violation, recv, pc>>

(***************************************************************************)
(* The slot task: slot_loop                                                *)
(***************************************************************************)

\* One poll of await_command(t).
SlotPoll(t) ==
  /\ pc[t] = "run"   \* src: let cmd = core.slots().await_command(tag).await;
  /\ IF state[t] = "Ready"   \* src: SlotState::Ready => {
     THEN /\ state' = [state EXCEPT ![t] = "Executing"]   \* src: slot.state.set(SlotState::Executing);
          /\ executing' = executing + 1                   \* src: self.executing.set(self.executing.get() + 1);
          /\ pc' = [pc EXCEPT ![t] = "exec"]              \* src: Poll::Ready(slot.cmd.get())
          /\ UNCHANGED slotWaker
     ELSE /\ slotWaker' = [slotWaker EXCEPT ![t] = TRUE]   \* src: slot.waker.set(Some(cx.waker().clone()));
          /\ pc' = [pc EXCEPT ![t] = "parked"]             \* src: Poll::Pending
          /\ UNCHANGED <<state, executing>>
  /\ call' = NoCall     \* synth
  /\ UNCHANGED <<cmd, free, activity, tagWaiter, violation, recv>>

\* exec has returned.
SlotRespond(t) ==
  /\ pc[t] = "exec"                   \* src: let work = exec(tag, cmd).await;
  /\ BeginRespond(t)                  \* src: if !core.slots().begin_respond(tag) {
  /\ pc' = [pc EXCEPT ![t] = "run"]   \* src: loop {

(***************************************************************************)
(* A transport that follows the protocol                                   *)
(***************************************************************************)

\* synth: the tags this step moved from one state to another, for the books
Moved(from, to) == {t \in Tags : state[t] = from /\ state'[t] = to}

RecvStep ==
  \/ /\ Claim \/ (AwaitTag /\ (recv = "woken" \/ rx # Tags))
     /\ rx' = rx \cup Moved("Free", "Receiving")
     /\ UNCHANGED tx
  \/ \E t \in rx :
       /\ recv = "run"
       /\ \/ \E c \in Cmds : \/ Submit(t, c) /\ rx' = rx \ {t}
                             \/ StashCmd(t, c) /\ UNCHANGED rx
          \/ RespondReceiving(t) /\ rx' = rx \ {t}
       /\ tx' = tx \cup Moved("Receiving", "Responding")
  \/ TakeActivity /\ UNCHANGED books

SlotStep(t) ==
  /\ SlotPoll(t) \/ SlotRespond(t)
  /\ tx' = tx \cup Moved("Executing", "Responding")   \* src: send.push(work);
  /\ UNCHANGED rx

SendStep(t) ==
  /\ t \in tx
  /\ ReleaseTag(t)
  /\ tx' = tx \ {t}
  /\ UNCHANGED rx

LegalNext == RecvStep \/ \E t \in Tags : SlotStep(t) \/ SendStep(t)
Fair == \A t \in Tags : WF_vars(SlotStep(t)) /\ WF_vars(SendStep(t))
LegalSpec == Init /\ [][LegalNext]_vars /\ Fair

(***************************************************************************)
(* A misbehaving transport                                                 *)
(***************************************************************************)

\* poison() is public: a transport may call it itself.
CallPoison(t) ==
  /\ Poison([tag |-> t, op |-> "poison", found |-> state[t]])
  /\ call' = NoCall
  /\ UNCHANGED <<core, pc>>

RogueNext ==
  /\ \/ Claim \/ AwaitTag \/ TakeActivity
     \/ \E t \in Tags :
          \/ SlotPoll(t) \/ SlotRespond(t)
          \/ \E c \in Cmds : Submit(t, c) \/ StashCmd(t, c)
          \/ RespondReceiving(t)
          \/ BeginRespond(t) /\ UNCHANGED pc
          \/ ReleaseTag(t)
          \/ CallPoison(t)
  /\ UNCHANGED books
RogueSpec == Init /\ [][RogueNext]_vars
====
