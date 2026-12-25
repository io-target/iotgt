---- MODULE TeardownBroken ----
\* Shows that each property of TeardownSpec can fail, as SlotqBroken does for SlotqSpec:
\* broken/<Property>.cfg checks that property alone, on the real model with one thing wrong.
EXTENDS TeardownSpec

\* A final check that reads the sender alone.
BugFreedOnlyWhenQuiet ==
  /\ td = "rest" /\ sender \in {"ended", "failed"}
  /\ td' = "clean"
  /\ TdOnly /\ UNCHANGED <<sendWaker, sendClosed, sender, unwedge, poolClosed, ex>>

\* poll_next that looks at `closed` before the list.
BugEndOnlyWhenEmpty ==
  /\ sender = "poll" /\ sendClosed
  /\ sender' = "ended"
  /\ Quiet
  /\ UNCHANGED <<work, sendWaker, sendClosed, cur, freePages, held, poolClosed, ex, td, unwedge>>

\* BufPool::close that sets the flag and wakes nobody.
BugNoLeaseParkedOnClosedPool ==
  /\ td = "idle"
  /\ poolClosed' = TRUE
  /\ td' = "q1"
  /\ TdOnly /\ UNCHANGED <<sendWaker, sendClosed, sender, unwedge, ex>>

\* SendList::close that sets the flag and does not wake the parked send loop.
BugDrains ==
  /\ td = "close"
  /\ sendClosed' = TRUE
  /\ td' = "signal"
  /\ TdOnly /\ UNCHANGED <<sendWaker, sender, unwedge, poolClosed, ex>>

SpecFreedOnlyWhenQuiet == TInit /\ [][TNext \/ BugFreedOnlyWhenQuiet]_all
SpecEndOnlyWhenEmpty == TInit /\ [][TNext \/ BugEndOnlyWhenEmpty]_all
SpecNoLeaseParkedOnClosedPool == TInit /\ [][TNext \/ BugNoLeaseParkedOnClosedPool]_all

\* No wrong step here: TSpec, whose exec may hang, with waits that have no budget.
SpecTeardownEnds ==
  TInit /\ [][Next(TRUE) \/ (td # "clean" /\ SenderPanic)]_all /\ WF_all(Td(TRUE))

\* HealthySpec, plus the wrong step.
SpecDrains == TInit /\ [][Next(TRUE) \/ BugDrains]_all /\ HealthyFair
====
