---- MODULE ReactorSpec ----
\* What the reactor guarantees of its slab entries. Safety.cfg checks all of it but
\* Reclaimed, which Live.cfg checks with fewer ops.
EXTENDS Reactor

Has(s, o) == \E k \in Keys : s[k] # Empty /\ s[k].op = o
InCq(q, o) == \E i \in 1 .. Len(q) : ~q[i].ignore /\ q[i].op = o

\* An entry is freed only on its terminal CQE: the kernel is done with the op, and no CQE of
\* it is left in the ring.
FreedOnTerminal ==
  [][\A o \in Ops : Has(slab, o) /\ ~Has(slab', o) => kern'[o] = "done" /\ ~InCq(cq', o)]_vars

\* A dropped future orphans its entry rather than freeing it.
DropOrphans ==
  [][\A o \in Ops :
       fut[o] = "live" /\ fut'[o] = "gone" /\ (kern[o] # "done" \/ InCq(cq, o)) =>
         /\ slab'[key[o]] # Empty
         /\ slab'[key[o]].op = o
         /\ slab'[key[o]].orphaned]_vars

\* No entry is freed twice: a future removes only an entry that is there and is its own.
FreedOnce ==
  [][removal' # NoRemoval =>
       slab[removal'.key] # Empty /\ slab[removal'.key].op = removal'.by]_vars

\* No entry is leaked once its terminal CQE arrives: each has a future that will free it, or
\* is an orphan whose terminal CQE is still to be reaped. And each live future has its entry.
NoLeak ==
  /\ \A k \in Keys : slab[k] # Empty =>
       LET o == slab[k].op IN
       IF slab[k].orphaned
       THEN fut[o] = "gone" /\ (kern[o] # "done" \/ InCq(cq, o))
       ELSE fut[o] = "live" /\ key[o] = k
  /\ \A o \in Ops : fut[o] = "live" => slab[key[o]] # Empty /\ slab[key[o]].op = o

\* An orphaned entry holds no result: nobody is left to take it.
OrphanDrained == \A k \in Keys : slab[k] # Empty /\ slab[k].orphaned => slab[k].results = 0

\* A completion for an orphaned entry is not delivered to a reused slot: the entry at a CQE's
\* key is the one of the op that the CQE is for.
NoStaleDelivery ==
  \A i \in 1 .. Len(cq) : ~cq[i].ignore =>
    slab[cq[i].key] # Empty /\ slab[cq[i].key].op = cq[i].op

\* Nor does the cancel of an orphaned entry reach the op that reuses its slot.
CancelOwn == ~misfire

\* An orphaned entry is freed in the end, unless Reactor::drop gives up first.
Reclaimed == \A o \in Ops : (fut[o] = "gone" /\ Has(slab, o)) ~> (~Has(slab, o) \/ forgotten)
====
