---- MODULE TeardownSpec ----
\* What teardown guarantees, beside what SlotqSpec says of the slots. The .cfg files say
\* which spec each property is checked with.
EXTENDS Teardown, SlotqSpec

\* Slot memory is freed only once no slot is executing and the send loop has returned.
FreedOnlyWhenQuiet ==
  td = "clean" => /\ executing = 0
                  /\ \A t \in Tags : state[t] # "Executing"
                  /\ sender \in {"ended", "failed"}

\* Work queued on the send list is delivered before the send loop sees the end: `next` gives
\* None only on a list that is closed and empty.
EndOnlyWhenEmpty == [][sender' = "ended" /\ sender # "ended" => work = <<>> /\ sendClosed]_all

\* After the pool is closed no lease is parked: close wakes each one, and none parks again.
NoLeaseParkedOnClosedPool == poolClosed => \A t \in Tags : ex[t] # "leaseParked"

\* Teardown terminates, by the drain or by the leak,
TeardownEnds == td # "idle" ~> Over
\* and by the drain if everything it waits for ends within the budgets.
Drains == td # "idle" ~> td = "clean"
====
