---- MODULE SlotqBroken ----
\* Shows that each property of SlotqSpec can fail. Each variant is the real model plus one
\* wrong step that the engine could take. broken/<Property>.cfg checks that property alone,
\* and testing/tlc.sh wants it violated.
EXTENDS SlotqSpec

\* release_tag that accepts a Ready slot.
BugTransitions == \E t \in Tags :
  /\ state[t] = "Ready"
  /\ state' = [state EXCEPT ![t] = "Free"]
  /\ free' = Append(free, t)
  /\ WakeTagWaiter
  /\ call' = [op |-> "release_tag", tag |-> t]
  /\ UNCHANGED <<cmd, executing, slotWaker, activity, violation, pc, rx, tx>>

\* begin_respond that forgets the counter.
BugExecutingCount == \E t \in Tags :
  /\ pc[t] = "exec" /\ state[t] = "Executing"
  /\ state' = [state EXCEPT ![t] = "Responding"]
  /\ pc' = [pc EXCEPT ![t] = "run"]
  /\ tx' = tx \cup {t}
  /\ call' = [op |-> "begin_respond", tag |-> t]
  /\ UNCHANGED <<cmd, free, executing, tagWaiter, slotWaker, activity, violation, recv, rx>>

\* A double release that pushes the tag again.
BugFreelist == \E t \in Tags :
  /\ state[t] = "Free"
  /\ free' = Append(free, t)
  /\ call' = [op |-> "release_tag", tag |-> t]
  /\ UNCHANGED <<state, cmd, executing, tagWaiter, slotWaker, activity, violation, recv, pc, rx, tx>>

\* A refused submit that still stores the command.
BugRefusalChangesNothing == \E t \in Tags, c \in Cmds :
  /\ state[t] # "Receiving"
  /\ Poison([tag |-> t, op |-> "submit", found |-> state[t]])
  /\ cmd' = [cmd EXCEPT ![t] = c]
  /\ call' = [op |-> "submit", tag |-> t]
  /\ UNCHANGED <<state, free, executing, slotWaker, activity, pc, rx, tx>>

\* The last violation wins.
BugFirstViolationSticky == \E t \in Tags :
  /\ state[t] # "Responding"
  /\ violation' = [tag |-> t, op |-> "release_tag", found |-> state[t]]
  /\ WakeTagWaiter
  /\ call' = [op |-> "release_tag", tag |-> t]
  /\ UNCHANGED <<core, pc, rx, tx>>

\* claim_tag that leaves the tag on the freelist.
BugNeverPoisoned ==
  LET t == free[Len(free)] IN
  /\ recv = "run" /\ free # <<>> /\ state[t] = "Free"
  /\ state' = [state EXCEPT ![t] = "Receiving"]
  /\ rx' = rx \cup {t}
  /\ call' = [op |-> "claim_tag", tag |-> t]
  /\ UNCHANGED <<cmd, free, executing, tagWaiter, slotWaker, activity, violation, recv, pc, tx>>

\* poison that does not wake the parked claim.
BugWakeNotLost == \E t \in Tags :
  /\ state[t] # "Responding"
  /\ violation' = IF violation = None THEN [tag |-> t, op |-> "release_tag", found |-> state[t]] ELSE violation
  /\ call' = [op |-> "release_tag", tag |-> t]
  /\ UNCHANGED <<core, tagWaiter, recv, pc, rx, tx>>

\* release_tag that does not wake the parked claim.
BugParkedClaimEnds == \E t \in tx :
  /\ state[t] = "Responding"
  /\ state' = [state EXCEPT ![t] = "Free"]
  /\ free' = Append(free, t)
  /\ tx' = tx \ {t}
  /\ call' = [op |-> "release_tag", tag |-> t]
  /\ UNCHANGED <<cmd, executing, tagWaiter, slotWaker, activity, violation, recv, pc, rx>>

SpecTransitions == Init /\ [][RogueNext \/ BugTransitions]_vars
SpecExecutingCount == Init /\ [][LegalNext \/ BugExecutingCount]_vars /\ Fair
SpecFreelist == Init /\ [][RogueNext \/ BugFreelist]_vars
SpecRefusalChangesNothing == Init /\ [][RogueNext \/ BugRefusalChangesNothing]_vars
SpecFirstViolationSticky == Init /\ [][RogueNext \/ BugFirstViolationSticky]_vars
SpecNeverPoisoned == Init /\ [][LegalNext \/ BugNeverPoisoned]_vars /\ Fair
SpecWakeNotLost == Init /\ [][RogueNext \/ BugWakeNotLost]_vars
SpecParkedClaimEnds == Init /\ [][LegalNext \/ BugParkedClaimEnds]_vars /\ Fair
====
