------------------------ MODULE IncrementSettlement ------------------------
EXTENDS Naturals
VARIABLES generation, pending, consumed, durable, execution, dataReady,
          continuous, stamped, staleClear
vars == <<generation, pending, consumed, durable, execution, dataReady,
          continuous, stamped, staleClear>>

Init ==
    /\ generation = 0 /\ pending = FALSE /\ consumed = 0 /\ durable = FALSE
    /\ execution = "idle" /\ stamped = FALSE /\ staleClear = FALSE
    /\ dataReady \in BOOLEAN /\ continuous \in BOOLEAN

Publish ==
    /\ generation < 3
    /\ generation' = generation + 1
    /\ pending' = TRUE
    /\ UNCHANGED <<consumed, durable, execution, dataReady, continuous, stamped, staleClear>>

Execute ==
    /\ execution = "idle" /\ pending
    /\ consumed' = generation
    /\ execution' \in {"complete", "empty", "deferred", "failed"}
    /\ UNCHANGED <<generation, pending, durable, dataReady, continuous, stamped, staleClear>>

Commit ==
    /\ execution # "idle" /\ durable = FALSE
    /\ durable' = TRUE
    /\ stamped' = (execution \in {"complete", "empty"} /\ dataReady /\ continuous)
    /\ UNCHANGED <<generation, pending, consumed, execution, dataReady, continuous, staleClear>>

Acknowledge ==
    /\ durable /\ stamped /\ pending /\ consumed = generation
    /\ pending' = FALSE
    /\ staleClear' = (consumed # generation)
    /\ UNCHANGED <<generation, consumed, durable, execution, dataReady, continuous, stamped>>

Restart ==
    /\ execution # "idle"
    /\ execution' = "idle" /\ consumed' = 0 /\ durable' = FALSE /\ stamped' = FALSE
    /\ dataReady' \in BOOLEAN /\ continuous' \in BOOLEAN
    /\ UNCHANGED <<generation, pending, staleClear>>

Done == /\ generation = 3 /\ pending = FALSE /\ UNCHANGED vars
Next == Publish \/ Execute \/ Commit \/ Acknowledge \/ Restart \/ Done
Spec == Init /\ [][Next]_vars
TypeOK ==
    /\ generation \in 0..3 /\ consumed \in 0..generation
    /\ execution \in {"idle","empty","complete","deferred","failed"}
    /\ pending \in BOOLEAN /\ durable \in BOOLEAN /\ stamped \in BOOLEAN
    /\ staleClear \in BOOLEAN /\ dataReady \in BOOLEAN /\ continuous \in BOOLEAN
OnlyCompleteCanStamp ==
    stamped => (durable /\ execution \in {"complete","empty"} /\ dataReady /\ continuous)
NoStaleAcknowledgement == staleClear = FALSE
NoGenerationReuse == (consumed # 0 /\ consumed < generation) => pending
=============================================================================
