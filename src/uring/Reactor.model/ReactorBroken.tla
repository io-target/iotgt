---- MODULE ReactorBroken ----
\* Shows that each property of ReactorSpec can fail. Each variant is the real model plus one
\* wrong step that the reactor could take. broken/<Property>.cfg checks that property alone,
\* and testing/tlc.sh wants it violated.
EXTENDS ReactorSpec

\* A drop that frees the entry of an op still in flight.
BugFreedOnTerminal == \E o \in Ops :
  /\ ~closed /\ fut[o] = "live" /\ ~slab[key[o]].terminated
  /\ fut' = [fut EXCEPT ![o] = "gone"]
  /\ Remove(o)
  /\ UNCHANGED <<key, sq, shots, kernel, closed, forgotten>>

\* A drop that does not tell the reactor.
BugDropOrphans == \E o \in Ops :
  /\ ~closed /\ fut[o] = "live" /\ ~slab[key[o]].terminated
  /\ fut' = [fut EXCEPT ![o] = "gone"]
  /\ removal' = NoRemoval
  /\ UNCHANGED <<slab, key, sq, shots, kernel, closed, forgotten>>

\* A drop that does not look at `done`, and frees whatever is at its old key.
BugFreedOnce == \E o \in Ops :
  /\ ~closed /\ fut[o] = "done" /\ slab[key[o]] # Empty /\ slab[key[o]].terminated
  /\ fut' = [fut EXCEPT ![o] = "gone"]
  /\ Remove(o)
  /\ UNCHANGED <<key, sq, shots, kernel, closed, forgotten>>

\* reap() that throws away an orphan's CQE before it looks whether it is the last.
BugNoLeak ==
  /\ ~forgotten /\ cq # <<>> /\ ~Head(cq).ignore /\ slab[Head(cq).key].orphaned
  /\ cq' = Tail(cq)
  /\ removal' = NoRemoval
  /\ UNCHANGED <<slab, fut, key, sq, shots, kern, cancelled, misfire, closed, forgotten>>

\* orphan() that keeps the results nobody took.
BugOrphanDrained == \E o \in Multi :
  /\ ~closed /\ fut[o] = "live" /\ ~slab[key[o]].terminated
  /\ fut' = [fut EXCEPT ![o] = "gone"]
  /\ slab' = [slab EXCEPT ![key[o]].orphaned = TRUE]
  /\ Push([t |-> "cancel", op |-> o, key |-> key[o]])
  /\ removal' = NoRemoval
  /\ UNCHANGED <<key, shots, closed, forgotten>>

\* poll_next that takes the first result for the last.
BugNoStaleDelivery == \E o \in Multi :
  /\ ~closed /\ fut[o] = "live" /\ slab[key[o]].results > 0
  /\ fut' = [fut EXCEPT ![o] = "done"]
  /\ Remove(o)
  /\ UNCHANGED <<key, sq, shots, kernel, closed, forgotten>>

\* A cancel that is queued only after the entry was freed.
BugCancelOwn == \E o \in Ops :
  /\ ~closed /\ fut[o] = "gone" /\ ~Has(slab, o)
  /\ Push([t |-> "cancel", op |-> o, key |-> key[o]])
  /\ removal' = NoRemoval
  /\ UNCHANGED <<slab, fut, key, shots, closed, forgotten>>

\* orphan() that queues no cancel.
BugReclaimed == \E o \in Ops :
  /\ ~closed /\ fut[o] = "live" /\ ~slab[key[o]].terminated
  /\ fut' = [fut EXCEPT ![o] = "gone"]
  /\ slab' = [slab EXCEPT ![key[o]].orphaned = TRUE]
  /\ removal' = NoRemoval
  /\ UNCHANGED <<key, sq, shots, kernel, closed, forgotten>>

SpecFreedOnTerminal == Init /\ [][Next \/ BugFreedOnTerminal]_vars
SpecDropOrphans == Init /\ [][Next \/ BugDropOrphans]_vars
SpecFreedOnce == Init /\ [][Next \/ BugFreedOnce]_vars
SpecNoLeak == Init /\ [][Next \/ BugNoLeak]_vars
SpecOrphanDrained == Init /\ [][Next \/ BugOrphanDrained]_vars
SpecNoStaleDelivery == Init /\ [][Next \/ BugNoStaleDelivery]_vars
SpecCancelOwn == Init /\ [][Next \/ BugCancelOwn]_vars
SpecReclaimed == Init /\ [][Next \/ BugReclaimed]_vars /\ Fair
====
