---- MODULE ReactorTrace ----
(***************************************************************************)
(* Replays what a test of ../../../tests/uring_drop_stress.rs recorded.    *)
(* The test writes module Trace: Recorded, one record per event, and       *)
(* SqEntries, the ring's size.                                             *)
(*                                                                         *)
(* An event is a step of the model, and the state after it must show the   *)
(* numbers that the test saw. What the test cannot see (Enter, Reap and    *)
(* the kernel's steps) may come before a "park" event, and no further than *)
(* the counters of that event; TLC searches for the steps that fit.        *)
(***************************************************************************)
EXTENDS Reactor, Trace

CONSTANT Change   \* "none", or how to falsify the recording

VARIABLES
  i,      \* events taken
  sqes,   \* src: pub sqes: u64,
  cqes,   \* src: pub cqes: u64,
  parks   \* src: pub parks: u64,

Events ==
  CASE Change = "none" -> Recorded
    \* Each drop has freed an entry more than it did.
    [] Change = "freed at drop" ->
         [j \in 1 .. Len(Recorded) |->
            IF Recorded[j].e = "drop" THEN [Recorded[j] EXCEPT !.pending = @ - 1] ELSE Recorded[j]]
    \* Every op gets the first one's key, whether its entry is free or not.
    [] Change = "key reused" ->
         [j \in 1 .. Len(Recorded) |->
            IF Recorded[j].e = "submit" THEN [Recorded[j] EXCEPT !.key = Recorded[1].key] ELSE Recorded[j]]

Submits == {j \in 1 .. Len(Events) : Events[j].e = "submit"}
TraceOps == {Events[j].op : j \in Submits}
TraceMulti == {Events[j].op : j \in {s \in Submits : Events[s].multi}}
TraceKeys == {Events[j].key : j \in Submits}
TraceShots == Events[Len(Events)].cqes

ev == Events[i + 1]

\* Whether a poll of op o now returns Ready.
Ready(o) == slab[key[o]].results > 0 \/ slab[key[o]].terminated

Event ==
  /\ i < Len(Events)
  /\ i' = i + 1
  /\ \/ /\ ev.e = "submit"
        /\ Submit(ev.op)
        /\ key'[ev.op] = ev.key
        /\ sqes' = sqes + 1
     \/ /\ ev.e = "poll"
        /\ PollSingle(ev.op) \/ PollNext(ev.op)
        /\ Ready(ev.op) = ev.ready
        /\ (fut'[ev.op] = "done") = ev.done
        /\ UNCHANGED sqes
     \/ /\ ev.e = "drop"
        /\ Drop(ev.op)
        /\ sqes' = IF sq' = sq THEN sqes ELSE sqes + 1
     \/ /\ ev.e = "park"
        /\ UNCHANGED <<vars, sqes>>
  /\ UNCHANGED <<cqes, parks>>
  /\ Cardinality({k \in Keys : slab'[k] # Empty}) = ev.pending
  /\ sqes' = ev.sqes
  /\ cqes = ev.cqes
  /\ parks = ev.parks

Hidden ==
  /\ i < Len(Events) /\ ev.e = "park"
  /\ \/ Enter /\ parks < ev.parks /\ parks' = parks + 1 /\ UNCHANGED cqes
     \/ Reap /\ cq # <<>> /\ cqes' = cqes + Len(cq) /\ cqes' <= ev.cqes /\ UNCHANGED parks
     \/ /\ cqes + Len(cq) < ev.cqes
        /\ \E o \in Ops : KComplete(o) \/ KMore(o)
        /\ UNCHANGED <<cqes, parks>>
  /\ UNCHANGED <<i, sqes>>

TraceInit == Init /\ i = 0 /\ sqes = 0 /\ cqes = 0 /\ parks = 0
TraceSpec == TraceInit /\ [][Event \/ Hidden]_<<vars, i, sqes, cqes, parks>>

\* The model takes the recording if TLC finds this violated: a run got to the last event.
Unfinished == i < Len(Events)
====
