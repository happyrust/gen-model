---- MODULE ModelRequestQueue ----
\* One DESI at a fixed target T=2. Floor 0 means full rebuild, 1 means
\* incremental work and 2 means no explicit model request.
EXTENDS Naturals
VARIABLES reinitialize, enabled, queuedData, queuedFloor, runningData, runningFloor,
          outstanding, forbiddenDispatch
vars == <<reinitialize, enabled, queuedData, queuedFloor, runningData, runningFloor,
          outstanding, forbiddenDispatch>>

None == 2
Wider(a, b) == IF a < b THEN a ELSE b
Running == runningData \/ runningFloor # None

Init ==
    /\ reinitialize = FALSE
    /\ enabled = TRUE
    /\ queuedData = FALSE
    /\ queuedFloor = None
    /\ runningData = FALSE
    /\ runningFloor = None
    /\ outstanding = None
    /\ forbiddenDispatch = FALSE

\* Only the data half can be covered by a window in flight.
Enqueue(data, floor) ==
    /\ UNCHANGED reinitialize
    /\ queuedData' = (queuedData \/ (data /\ ~runningData))
    /\ queuedFloor' = Wider(queuedFloor, floor)
    /\ outstanding' = Wider(outstanding, floor)
    /\ UNCHANGED <<enabled, runningData, runningFloor, forbiddenDispatch>>

EnqueueData == Enqueue(TRUE, None)
EnqueueFull == Enqueue(FALSE, 0)
EnqueueMixed == Enqueue(TRUE, 0)
EnqueueNarrow == Enqueue(FALSE, 1)

SwitchStage ==
    /\ UNCHANGED reinitialize
    /\ enabled' = ~enabled
    /\ UNCHANGED <<queuedData, queuedFloor, runningData, runningFloor, outstanding, forbiddenDispatch>>

\* next_dispatch_with_model_stage splits a mixed row under the queue lock.
Dispatch ==
    /\ reinitialize' = FALSE
    /\ ~Running
    /\ queuedData \/ (enabled /\ queuedFloor # None)
    /\ runningData' = queuedData
    /\ runningFloor' = IF enabled THEN queuedFloor ELSE None
    /\ queuedData' = FALSE
    /\ queuedFloor' = IF enabled THEN None ELSE queuedFloor
    /\ forbiddenDispatch' = (~enabled /\ runningFloor' # None)
    /\ UNCHANGED <<enabled, outstanding>>

\* Retire only the covered data half. Keep the model request in the queued slot.
Retire ==
    /\ ~reinitialize /\ UNCHANGED reinitialize
    /\ ~Running /\ queuedData
    /\ queuedData' = FALSE
    /\ UNCHANGED <<enabled, queuedFloor, runningData, runningFloor, outstanding, forbiddenDispatch>>

\* A frozen task absorbs work of the same kind only within its coverage.
Absorb ==
    /\ ~reinitialize /\ UNCHANGED reinitialize
    /\ Running /\ (queuedData \/ queuedFloor # None)
    /\ runningData = queuedData /\ runningFloor <= queuedFloor
    /\ queuedData' = FALSE /\ queuedFloor' = None
    /\ UNCHANGED <<enabled, runningData, runningFloor, outstanding, forbiddenDispatch>>

YieldWindow ==
    /\ runningData
    /\ queuedData' = TRUE
    /\ queuedFloor' = Wider(queuedFloor,runningFloor)
    /\ runningData' = FALSE /\ runningFloor' = None
    /\ UNCHANGED <<enabled, outstanding, forbiddenDispatch, reinitialize>>

Finish ==
    /\ UNCHANGED reinitialize
    /\ Running
    /\ outstanding' = IF runningFloor <= outstanding THEN queuedFloor ELSE outstanding
    /\ runningData' = FALSE /\ runningFloor' = None
    /\ UNCHANGED <<enabled, queuedData, queuedFloor, forbiddenDispatch>>

Reinitialize ==
    /\ reinitialize' = TRUE /\ queuedData' = TRUE
    /\ UNCHANGED <<enabled, queuedFloor, runningData, runningFloor, outstanding, forbiddenDispatch>>

Next == Reinitialize \/ EnqueueData \/ EnqueueFull \/ EnqueueMixed \/ EnqueueNarrow
        \/ SwitchStage \/ Dispatch \/ Retire \/ Absorb \/ Finish \/ YieldWindow
Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ reinitialize \in BOOLEAN /\ (reinitialize => queuedData)
    /\ enabled \in BOOLEAN /\ queuedData \in BOOLEAN /\ runningData \in BOOLEAN
    /\ queuedFloor \in 0..2 /\ runningFloor \in 0..2 /\ outstanding \in 0..2
    /\ forbiddenDispatch \in BOOLEAN
ModelRequestPreserved == Wider(queuedFloor, runningFloor) = outstanding
ModelGate == ~forbiddenDispatch
DataCanRun == (~Running /\ queuedData) => ENABLED Dispatch
ModelCanResume == (~Running /\ enabled /\ queuedFloor # None) => ENABLED Dispatch
====
