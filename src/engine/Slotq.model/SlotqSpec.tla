---- MODULE SlotqSpec ----
\* What the slot lifecycle guarantees. Legal.cfg and Rogue.cfg say which transport each
\* property is checked with.
EXTENDS Slotq

\* The only transitions are Free->Receiving->Ready->Executing->Responding->Free plus
\* Receiving->Responding.
Edges == { <<"Free", "Receiving">>, <<"Receiving", "Ready">>, <<"Ready", "Executing">>,
           <<"Executing", "Responding">>, <<"Responding", "Free">>, <<"Receiving", "Responding">> }
Transitions == [][\A t \in Tags : state'[t] # state[t] => <<state[t], state'[t]>> \in Edges]_vars

\* The executing counter equals the number of slots in Executing.
ExecutingCount == executing = Cardinality({t \in Tags : state[t] = "Executing"})

\* A tag is on the freelist exactly when its slot is Free, with no duplicates.
Freelist ==
  /\ \A t \in Tags : state[t] = "Free" <=> \E i \in 1 .. Len(free) : free[i] = t
  /\ \A i, j \in 1 .. Len(free) : i # j => free[i] # free[j]

\* A refused transition changes no state: a call on a slot in the wrong state poisons the
\* queue, and that is all it does. claim_tag is never refused here, because Freelist holds:
\* its entry checks nothing.
Needs == [claim_tag |-> "Free", submit |-> "Receiving", stash_cmd |-> "Receiving",
          respond_receiving |-> "Receiving", begin_respond |-> "Executing",
          release_tag |-> "Responding"]
RefusalChangesNothing ==
  [][(call' # NoCall /\ state[call'.tag] # Needs[call'.op]) =>
       (UNCHANGED core /\ violation' # None)]_vars

\* The first violation is sticky, and it says what was wrong: the refused call, its tag, and
\* the state the slot was in, which is not the one the call needs.
\* A direct poison() is no refused call: only its op and state are checked.
FirstViolationSticky ==
  [][IF violation # None
     THEN violation' = violation
     ELSE violation' # None =>
            /\ violation'.found = state[violation'.tag]
            /\ IF call' = NoCall
               THEN violation'.op = "poison"
               ELSE /\ violation'.op = call'.op
                    /\ violation'.tag = call'.tag
                    /\ violation'.found # Needs[call'.op]]_vars

\* A transport that follows the protocol never poisons the queue.
NeverPoisoned == violation = None

\* A parked tag claim is always woken by a release or by poisoning: the step itself wakes it,
WakeNotLost ==
  [][(violation' # None \/ Moved("Responding", "Free") # {}) => recv' # "parked"]_vars
\* and with a legal transport such a step always comes.
ParkedClaimEnds == recv = "parked" ~> recv # "parked"
====
