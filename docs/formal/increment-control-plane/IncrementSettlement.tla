------------------------ MODULE IncrementSettlement ------------------------
EXTENDS Naturals
VARIABLES generation, pending, consumed, durable, execution, dataReady,
          continuous, stamped, staleClear, geometry, rootsMatch, roomReady, roomStamp
vars == <<generation, pending, consumed, durable, execution, dataReady,
          continuous, stamped, staleClear, geometry, rootsMatch, roomReady, roomStamp>>

Modes == {"idle","empty","complete","explicit","deferred","failed","retired","unresolved"}
Covered == execution \in {"complete","empty","explicit"} /\ rootsMatch
Init ==
    /\ generation = 0 /\ pending = FALSE /\ consumed = 0 /\ durable = FALSE
    /\ execution = "idle" /\ stamped = FALSE /\ staleClear = FALSE
    /\ dataReady \in BOOLEAN /\ continuous \in BOOLEAN
    /\ geometry = FALSE /\ rootsMatch = FALSE /\ roomReady = FALSE /\ roomStamp = FALSE

Publish ==
    /\ generation < 3
    /\ generation' = generation + 1
    /\ pending' = TRUE
    /\ UNCHANGED <<consumed, durable, execution, dataReady, continuous, stamped,
                   staleClear, geometry, rootsMatch, roomReady, roomStamp>>

Execute ==
    /\ execution = "idle" /\ pending
    /\ execution' \in Modes \ {"idle"}
    /\ consumed' = IF execution' = "unresolved" THEN 0 ELSE generation
    /\ rootsMatch' \in BOOLEAN /\ roomReady' \in BOOLEAN
    /\ UNCHANGED <<generation, pending, durable, dataReady, continuous, stamped,
                   staleClear, geometry, roomStamp>>

Commit ==
    /\ execution # "idle" /\ durable = FALSE
    /\ durable' = TRUE
    /\ stamped' = (Covered /\ dataReady /\ continuous)
    /\ geometry' = (Covered /\ (stamped' \/ execution = "explicit"))
    /\ roomStamp' = (stamped' /\ roomReady)
    /\ UNCHANGED <<generation, pending, consumed, execution, dataReady, continuous,
                   staleClear, rootsMatch, roomReady>>

Acknowledge ==
    /\ durable /\ pending /\ consumed = generation
    /\ stamped \/ (execution = "retired" /\ rootsMatch)
    /\ pending' = FALSE
    /\ staleClear' = (consumed # generation)
    /\ UNCHANGED <<generation, consumed, durable, execution, dataReady, continuous,
                   stamped, geometry, rootsMatch, roomReady, roomStamp>>

Restart ==
    /\ execution # "idle"
    /\ execution' = "idle" /\ consumed' = 0 /\ durable' = FALSE /\ stamped' = FALSE
    /\ geometry' = FALSE /\ roomStamp' = FALSE /\ rootsMatch' = FALSE /\ roomReady' = FALSE
    /\ dataReady' \in BOOLEAN /\ continuous' \in BOOLEAN
    /\ UNCHANGED <<generation, pending, staleClear>>

Done == /\ generation = 3 /\ pending = FALSE /\ UNCHANGED vars
Next == Publish \/ Execute \/ Commit \/ Acknowledge \/ Restart \/ Done
Spec == Init /\ [][Next]_vars
TypeOK ==
    /\ generation \in 0..3 /\ consumed \in 0..generation
    /\ execution \in Modes
    /\ pending \in BOOLEAN /\ durable \in BOOLEAN /\ stamped \in BOOLEAN
    /\ staleClear \in BOOLEAN /\ dataReady \in BOOLEAN /\ continuous \in BOOLEAN
    /\ geometry \in BOOLEAN /\ rootsMatch \in BOOLEAN
    /\ roomReady \in BOOLEAN /\ roomStamp \in BOOLEAN
OnlyCompleteCanStamp ==
    stamped => (durable /\ execution \in {"complete","empty","explicit"} /\ rootsMatch /\ dataReady /\ continuous)
NoFalseGeometry ==
    geometry => (durable /\ rootsMatch /\ execution \in {"complete","empty","explicit"}
                 /\ (stamped \/ execution = "explicit"))
NoFalseRoomAlignment == roomStamp => (roomReady /\ stamped)
NoPrematureClear ==
    (~pending /\ execution # "idle") =>
        (durable /\ rootsMatch /\ (stamped \/ execution = "retired"))
NoStaleAcknowledgement == staleClear = FALSE
NoGenerationReuse == (consumed # 0 /\ consumed < generation) => pending
=============================================================================
