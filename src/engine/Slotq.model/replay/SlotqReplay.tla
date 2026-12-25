---- MODULE SlotqReplay ----
\* Replays the traces that tests/slotq_trace.rs records from the real SlotArray: each must
\* be a behaviour of the model. A step of a trace is one call, what the engine's public
\* accessors showed after it, and which tasks were parked then: the recv task, then each
\* slot's. TLC deadlocks on a trace that the model cannot follow.
EXTENDS Slotq, SlotqTraces

ASSUME Traces # <<>>   \* no trace at all would pass

VARIABLES n, i   \* the trace, and how many of its steps are done
T == Traces[n]

\* The action of the model that the call is. A begin_respond by the slot task also moves pc.
Do(e) ==
  CASE e.op = "claim_tag" -> Claim
    [] e.op = "await_tag" -> AwaitTag
    [] e.op = "submit" -> \E c \in Cmds : Submit(e.tag, c)
    [] e.op = "stash_cmd" -> \E c \in Cmds : StashCmd(e.tag, c)
    [] e.op = "respond_receiving" -> RespondReceiving(e.tag)
    [] e.op = "await_command" -> SlotPoll(e.tag)
    [] e.op = "begin_respond" -> IF pc[e.tag] = "exec" THEN SlotRespond(e.tag)
                                 ELSE BeginRespond(e.tag) /\ UNCHANGED pc
    [] e.op = "release_tag" -> ReleaseTag(e.tag)

\* The new state is what the test saw.
Seen(e) ==
  /\ \A t \in Tags : state'[t] = e.state[t + 1]
  /\ executing' = e.executing
  /\ Len(free') = e.free
  /\ e.parked[1] = (recv' = "parked")
  /\ \A t \in Tags : e.parked[t + 2] = (pc'[t] = "parked")
  /\ e.viol = IF violation' = None THEN <<>>
              ELSE <<violation'.tag, violation'.op, violation'.found>>

ReplayNext ==
  \/ /\ i < Len(T.steps)
     /\ Do(T.steps[i + 1])
     /\ IF T.legal THEN LegalNext ELSE RogueNext
     /\ Seen(T.steps[i + 1])
     /\ i' = i + 1 /\ n' = n
  \/ i = Len(T.steps) /\ UNCHANGED <<vars, n, i>>

ReplaySpec == Init /\ n \in 1 .. Len(Traces) /\ i = 0 /\ [][ReplayNext]_<<vars, n, i>>
====
