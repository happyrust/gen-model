---- MODULE IncrementRecovery ----
EXTENDS Naturals
VARIABLES requested, owner, confirmed, applied, debt, sweep, stamped, validated, paused
vars == <<requested, owner, confirmed, applied, debt, sweep, stamped, validated, paused>>

Init ==
  /\ requested=0 /\ owner=0 /\ confirmed=0 /\ applied=0
  /\ debt=0 /\ sweep=0 /\ stamped=0 /\ validated=TRUE /\ paused=FALSE

Accept ==
  /\ requested < 2 /\ requested' = requested+1
  /\ UNCHANGED <<owner,confirmed,applied,debt,sweep,stamped,validated,paused>>
Start ==
  /\ ~paused /\ owner=0 /\ confirmed<requested
  /\ owner'=requested
  /\ UNCHANGED <<requested,confirmed,applied,debt,sweep,stamped,validated,paused>>
Apply ==
  /\ owner > applied /\ applied'=owner
  /\ UNCHANGED <<requested,owner,confirmed,debt,sweep,stamped,validated,paused>>
Finish ==
  /\ owner>0 /\ owner'=0
  /\ confirmed'=IF owner=requested /\ applied>=owner THEN owner ELSE confirmed
  /\ UNCHANGED <<requested,applied,debt,sweep,stamped,validated,paused>>
LostReference ==
  /\ debt<2 /\ debt'=debt+1 /\ validated'=FALSE
  /\ UNCHANGED <<requested,owner,confirmed,applied,sweep,stamped,paused>>
Verify ==
  /\ ~validated /\ validated'=TRUE
  /\ UNCHANGED <<requested,owner,confirmed,applied,sweep,debt,stamped,paused>>
Recompute ==
  /\ validated /\ ~paused /\ sweep=0 /\ debt>stamped /\ sweep'=debt
  /\ UNCHANGED <<requested,owner,confirmed,applied,debt,validated,stamped,paused>>
Settle ==
  /\ sweep>0 /\ sweep'=0
  /\ stamped'=IF validated /\ sweep=debt THEN sweep ELSE stamped
  /\ UNCHANGED <<requested,owner,confirmed,applied,debt,validated,paused>>
Restart ==
  /\ owner'=0 /\ sweep'=0
  /\ validated'=(debt=stamped)
  /\ UNCHANGED <<requested,confirmed,applied,debt,stamped,paused>>
Toggle ==
  /\ paused'=~paused
  /\ UNCHANGED <<requested,owner,confirmed,applied,debt,sweep,stamped,validated>>
Next == Accept \/ Start \/ Apply \/ Finish \/ LostReference \/ Verify \/ Recompute \/ Settle \/ Restart \/ Toggle
Spec == Init /\ [][Next]_vars
DataFirst == confirmed<=applied /\ applied<=requested
NoStaleCompletion == [][confirmed' # confirmed => (owner=requested /\ confirmed'=owner)]_vars
NoStaleSettlement == [][stamped' # stamped => (validated /\ sweep=debt /\ stamped'=sweep)]_vars
NoFalseReady == stamped=debt => validated
PreserveRequest == [][requested' >= requested]_vars
====
