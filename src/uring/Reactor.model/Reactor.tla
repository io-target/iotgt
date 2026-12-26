---- MODULE Reactor ----
(***************************************************************************)
(* Who owns what the kernel can see: the slab entries of the reactor       *)
(* (../reactor.rs), the op futures that name them (../op.rs), and the      *)
(* kernel.                                                                 *)
(*                                                                         *)
(* One action is one atomic step of the code. All of the code runs on one  *)
(* thread, so building an op, one poll, one drop and one reap() are one    *)
(* step each. The kernel's own steps come at any time between them.        *)
(*                                                                         *)
(* `\* src:` quotes the Rust that a line stands for. `\* synth:` marks     *)
(* what the code has no line for.                                          *)
(*                                                                         *)
(* Assumed of the kernel:                                                  *)
(*   - It takes the SQEs in the order they were pushed.                    *)
(*   - ASYNC_CANCEL matches by user_data, and only ops it already took.    *)
(*   - An op ends with exactly one CQE without F_MORE, its last. Only a    *)
(*     MultiOp posts CQEs with F_MORE before that.                         *)
(*   - A cancelled op ends. (Only Reclaimed needs this.)                   *)
(*                                                                         *)
(* Left out:                                                               *)
(*   - what an entry holds (buffer, timespec, fd): it is freed with the    *)
(*     entry, so freeing the entry too early stands for it                 *)
(*   - the caller's memory that a raw op names: no entry holds it          *)
(*   - what a result carries: the fd of an accept is closed where its      *)
(*     result is thrown away (OpEntry::discard)                            *)
(*   - wakers, when park() returns, park probes and spin mode              *)
(*   - the fixed-buffer and fixed-file tables                              *)
(*   - a push that fails: submit_op removes the entry again, and orphan    *)
(*     goes on without its cancel                                          *)
(*   - an enter that takes only a part of the queue, or nothing            *)
(*   - CQ overflow, and a CQE whose key has no entry (NoStaleDelivery      *)
(*     shows that there is none)                                           *)
(*                                                                         *)
(* Limits:                                                                 *)
(*   - TLC checks the few ops and keys of the .cfg files, no more.         *)
(*   - A new op may get any vacant key. The slab picks one of them.        *)
(*   - Each op is submitted once. Its results are only counted.            *)
(***************************************************************************)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
  Ops,       \* synth: every op of the run
  Multi,     \* synth: the ops that are a MultiOp; the others are an Op
  Keys,      \* synth: the slab's keys
  SqCap,     \* src: pub sq_entries: u32,
  MaxShots   \* synth: the most CQEs with F_MORE that one op posts

Empty == [op |-> "none"]     \* synth: a vacant key
NoRemoval == [by |-> "none"] \* synth: the last step was no removal by a future

VARIABLES
  slab,       \* src: slab: RefCell<Slab<OpEntry>>,
  fut,        \* synth: op o's future is "new" (not built), "live", "done" or "gone" (dropped)
  key,        \* src: key: usize,
  sq,         \* synth: the SQEs pushed and not yet taken by the kernel
  kern,       \* synth: op o in the kernel: "none", "live" or "done" (its last CQE is posted)
  shots,      \* synth: how many CQEs with F_MORE op o has posted
  cancelled,  \* synth: the ops that an ASYNC_CANCEL has matched
  cq,         \* synth: the CQEs posted and not yet reaped, each with the op it is really for
  misfire,    \* synth: an ASYNC_CANCEL matched an op it was not queued for
  removal,    \* synth: the entry that the last step's poll or drop removed; or NoRemoval
  closed,     \* synth: Reactor::drop has begun
  forgotten   \* synth: Reactor::drop has given up

kernel == <<kern, cancelled, cq, misfire>>
vars == <<slab, fut, key, sq, shots, kernel, removal, closed, forgotten>>

Init ==
  /\ slab = [k \in Keys |-> Empty]   \* src: slab: RefCell::new(Slab::with_capacity(config.cq_entries as usize)),
  /\ fut = [o \in Ops |-> "new"]     \* synth: nothing has run yet
  /\ key = [o \in Ops |-> CHOOSE k \in Keys : TRUE]   \* synth: read only once the op is built
  /\ sq = <<>>                       \* synth: nothing has run yet
  /\ kern = [o \in Ops |-> "none"]   \* synth: nothing has run yet
  /\ shots = [o \in Ops |-> 0]       \* synth: nothing has run yet
  /\ cancelled = {}                  \* synth: nothing has run yet
  /\ cq = <<>>                       \* synth: nothing has run yet
  /\ misfire = FALSE                 \* synth: nothing has run yet
  /\ removal = NoRemoval             \* synth: nothing has run yet
  /\ closed = FALSE                  \* synth: nothing has run yet
  /\ forgotten = FALSE               \* synth: nothing has run yet

(***************************************************************************)
(* The kernel takes the submission queue                                   *)
(***************************************************************************)

\* synth: the kernel takes one SQE. ks is its state, as in Kernel.
Issue(ks, sqe) ==
  IF sqe.t = "op"
  THEN [ks EXCEPT !.kern[sqe.op] = "live"]
  ELSE LET hit == {o \in Ops : ks.kern[o] = "live" /\ key[o] = sqe.key} IN
       [ks EXCEPT !.cancelled = @ \cup hit,
                  !.cq = Append(@, [ignore |-> TRUE]),   \* src: .user_data(IGNORE_USER_DATA);
                  !.misfire = @ \/ hit \ {sqe.op} # {}]

RECURSIVE IssueAll(_, _)
IssueAll(ks, q) == IF q = <<>> THEN ks ELSE IssueAll(Issue(ks, Head(q)), Tail(q))

\* synth: the kernel has taken all of sq
TakeSq ==
  LET ks == IssueAll([kern |-> kern, cancelled |-> cancelled, cq |-> cq, misfire |-> misfire], sq) IN
  /\ kern' = ks.kern
  /\ cancelled' = ks.cancelled
  /\ cq' = ks.cq
  /\ misfire' = ks.misfire

Push(sqe) ==
  IF Len(sq) < SqCap
  THEN /\ sq' = Append(sq, sqe)   \* src: if ring.submission().push(sqe).is_ok() {
       /\ UNCHANGED kernel
  ELSE /\ TakeSq                  \* src: ring.submit()?;
       /\ sq' = <<sqe>>           \* src: .push(sqe)

(***************************************************************************)
(* The futures: Op and MultiOp                                             *)
(***************************************************************************)

\* Op::submit and MultiOp::submit: the entry is there before the first poll.
Submit(o) ==
  /\ ~closed /\ fut[o] = "new"   \* synth
  /\ \E k \in Keys :
       /\ slab[k] = Empty             \* src: let entry = slab.vacant_entry();
       /\ slab' = [slab EXCEPT ![k] = [op |-> o, terminated |-> FALSE, orphaned |-> FALSE, results |-> 0]]   \* src: entry.insert(OpEntry::new(resources, fd));
       /\ key' = [key EXCEPT ![o] = k]                 \* src: let key = entry.key();
       /\ Push([t |-> "op", op |-> o, key |-> k])      \* src: if let Err(err) = self.push_sqe(&sqe, class) {
  /\ fut' = [fut EXCEPT ![o] = "live"]   \* src: done: false,
  /\ removal' = NoRemoval                \* synth
  /\ UNCHANGED <<shots, closed, forgotten>>

\* A poll or a drop removes the entry at its key.
Remove(o) ==
  /\ slab' = [slab EXCEPT ![key[o]] = Empty]   \* src: slab.remove(self.key);
  /\ removal' = [by |-> o, key |-> key[o]]     \* synth

PollSingle(o) ==
  /\ ~closed /\ o \notin Multi   \* synth
  /\ fut[o] = "live"             \* src: assert!(!self.done, "op polled after completion");
  /\ slab[key[o]] # Empty        \* src: let entry = slab.get_mut(self.key).expect("op entry vanished");
  /\ IF slab[key[o]].results = 0   \* src: if !entry.has_result() {
     THEN /\ removal' = NoRemoval  \* src: return Poll::Pending;
          /\ UNCHANGED <<slab, fut>>
     ELSE /\ Remove(o)                          \* src: let mut entry = slab.remove(self.key);
          /\ fut' = [fut EXCEPT ![o] = "done"]  \* src: self.done = true;
  /\ UNCHANGED <<key, sq, shots, kernel, closed, forgotten>>

PollNext(o) ==
  /\ ~closed /\ o \in Multi   \* synth
  /\ fut[o] = "live"          \* src: if self.done {
  /\ slab[key[o]] # Empty     \* src: let entry = slab.get_mut(self.key).expect("op entry vanished");
  /\ LET entry == slab[key[o]] IN
     IF entry.results > 0   \* src: if let Some(result) = entry.pop_result() {
     THEN IF entry.terminated /\ entry.results = 1   \* src: if entry.terminated && !entry.has_result() {
          THEN /\ Remove(o)
               /\ fut' = [fut EXCEPT ![o] = "done"]   \* src: self.done = true;
          ELSE /\ slab' = [slab EXCEPT ![key[o]].results = @ - 1]   \* src: return Poll::Ready(Some(result));
               /\ removal' = NoRemoval                              \* synth
               /\ UNCHANGED fut
     ELSE IF entry.terminated   \* src: if entry.terminated {
          THEN /\ Remove(o)
               /\ fut' = [fut EXCEPT ![o] = "done"]   \* src: self.done = true;
          ELSE /\ removal' = NoRemoval   \* src: Poll::Pending
               /\ UNCHANGED <<slab, fut>>
  /\ UNCHANGED <<key, sq, shots, kernel, closed, forgotten>>

\* Op::drop and MultiOp::drop, with Reactor::orphan.
Drop(o) ==
  /\ ~closed /\ fut[o] \in {"live", "done"}   \* synth
  /\ fut' = [fut EXCEPT ![o] = "gone"]        \* synth
  /\ IF \/ fut[o] = "done"          \* src: if !self.done {
        \/ slab[key[o]] = Empty     \* src: let Some(entry) = slab.get_mut(key) else {
     THEN /\ removal' = NoRemoval
          /\ UNCHANGED <<slab, sq, kernel>>
     ELSE IF slab[key[o]].terminated   \* src: if entry.terminated {
          THEN /\ Remove(o)            \* src: slab.remove(key);
               /\ UNCHANGED <<sq, kernel>>
          ELSE /\ slab' = [slab EXCEPT ![key[o]].orphaned = TRUE,    \* src: entry.orphaned = true;
                                       ![key[o]].results = 0]        \* src: while let Some(result) = entry.pop_result() {
               /\ Push([t |-> "cancel", op |-> o, key |-> key[o]])   \* src: let _ = self.push_sqe(&cancel, SqeClass::Other);
               /\ removal' = NoRemoval                               \* synth
  /\ UNCHANGED <<key, shots, closed, forgotten>>

(***************************************************************************)
(* The reactor: park() and Reactor::drop, which both enter and reap        *)
(***************************************************************************)

Enter ==
  /\ ~forgotten   \* synth
  /\ TakeSq       \* src: .submit_with_args(1, &args);
  /\ sq' = <<>>   \* synth
  /\ removal' = NoRemoval   \* synth
  /\ UNCHANGED <<slab, fut, key, shots, closed, forgotten>>

\* What reap() makes of slab s with one CQE.
ReapOne(s, cqe) ==
  IF cqe.ignore THEN s   \* src: if key == IGNORE_USER_DATA {
  ELSE IF s[cqe.key] = Empty THEN s   \* src: let Some(entry) = slab.get_mut(key) else {
  ELSE LET entry == s[cqe.key]
           terminated == entry.terminated \/ ~cqe.more   \* src: if !result.more() {
       IN IF entry.orphaned   \* src: if entry.orphaned {
          THEN IF terminated  \* src: if entry.terminated {
               THEN [s EXCEPT ![cqe.key] = Empty]   \* src: slab.remove(key);
               ELSE s                               \* src: continue;
          ELSE [s EXCEPT ![cqe.key].terminated = terminated,   \* src: entry.terminated = true;
                         ![cqe.key].results = @ + 1]           \* src: entry.push_result(result);

RECURSIVE ReapAll(_, _)
ReapAll(s, q) == IF q = <<>> THEN s ELSE ReapAll(ReapOne(s, Head(q)), Tail(q))

Reap ==
  /\ ~forgotten                 \* synth
  /\ slab' = ReapAll(slab, cq)  \* src: for cqe in &mut completion {
  /\ cq' = <<>>                 \* synth
  /\ removal' = NoRemoval       \* synth
  /\ UNCHANGED <<fut, key, sq, shots, kern, cancelled, misfire, closed, forgotten>>

\* Reactor::drop runs once no future is left: each holds an Rc of the reactor.
Close ==
  /\ ~closed /\ \A o \in Ops : fut[o] \in {"new", "gone"}   \* src: reactor: Rc<Reactor>,
  /\ closed' = TRUE          \* src: fn drop(&mut self) {
  /\ removal' = NoRemoval    \* synth
  /\ UNCHANGED <<slab, fut, key, sq, shots, kernel, forgotten>>

\* After 500 rounds it leaks what is left. The model lets that come at any time.
Forget ==
  /\ closed /\ ~forgotten    \* synth
  /\ forgotten' = TRUE       \* src: std::mem::forget(entries);
  /\ removal' = NoRemoval    \* synth
  /\ UNCHANGED <<slab, fut, key, sq, shots, kernel, closed>>

(***************************************************************************)
(* The kernel posts a CQE                                                  *)
(***************************************************************************)

\* synth: the last CQE of an op
KComplete(o) ==
  /\ kern[o] = "live"
  /\ kern' = [kern EXCEPT ![o] = "done"]
  /\ cq' = Append(cq, [ignore |-> FALSE, op |-> o, key |-> key[o], more |-> FALSE])
  /\ removal' = NoRemoval
  /\ UNCHANGED <<slab, fut, key, sq, shots, cancelled, misfire, closed, forgotten>>

\* synth: a CQE with F_MORE
KMore(o) ==
  /\ kern[o] = "live" /\ o \in Multi /\ shots[o] < MaxShots
  /\ shots' = [shots EXCEPT ![o] = @ + 1]
  /\ cq' = Append(cq, [ignore |-> FALSE, op |-> o, key |-> key[o], more |-> TRUE])
  /\ removal' = NoRemoval
  /\ UNCHANGED <<slab, fut, key, sq, kern, cancelled, misfire, closed, forgotten>>

Next ==
  \/ Enter \/ Reap \/ Close \/ Forget
  \/ \E o \in Ops : Submit(o) \/ PollSingle(o) \/ PollNext(o) \/ Drop(o) \/ KComplete(o) \/ KMore(o)

\* The thread keeps parking, and a cancelled op ends. Nothing is assumed of the futures.
Fair ==
  /\ WF_vars(Enter) /\ WF_vars(Reap)
  /\ \A o \in Ops : WF_vars(o \in cancelled /\ KComplete(o))

Spec == Init /\ [][Next]_vars /\ Fair
====
