--------------------------- MODULE DaemonStartup ---------------------------
EXTENDS Naturals

CONSTANTS
    Start,
    Drain,
    Sweep,
    ListensWithin,
    MaxDaemons,
    BoundDrain,
    ReplaceStoppedLuned

VARIABLES
    clock,
    lockHolder,
    sockOwner,
    nextDaemon,
    dState,
    dUntil,
    ended,
    termed,
    stopperStarts,
    cPhase,
    cStarting,
    cChild,
    cDeadline

vars == <<
    clock, lockHolder, sockOwner, nextDaemon, dState, dUntil,
    ended, termed, stopperStarts, cPhase, cStarting, cChild, cDeadline
>>

Daemons == 1..MaxDaemons
ClockMax == Sweep + Start + 1
Holds(d) == dState[d] \in {"claimed", "serving", "unsocketed", "draining"}
Timed(d) == dState[d] \in {"claimed", "unsocketed", "draining"}

Init ==
    /\ clock = 0
    /\ lockHolder = 1
    /\ sockOwner = 1
    /\ nextDaemon = 2
    /\ dState = [d \in Daemons |-> IF d = 1 THEN "serving" ELSE "unborn"]
    /\ dUntil = [d \in Daemons |-> 0]
    /\ ended = FALSE
    /\ termed = 0
    /\ stopperStarts \in BOOLEAN
    /\ cPhase = "idle"
    /\ cStarting = "not_yet"
    /\ cChild = 0
    /\ cDeadline = 0

TypeOK ==
    /\ clock \in 0..ClockMax
    /\ lockHolder \in 0..MaxDaemons
    /\ sockOwner \in 0..MaxDaemons
    /\ nextDaemon \in 2..(MaxDaemons + 1)
    /\ dState \in [Daemons ->
        {"unborn", "spawned", "claimed", "serving", "unsocketed", "draining", "refused", "dead"}]
    /\ dUntil \in [Daemons -> 0..(ClockMax + ListensWithin)]
    /\ ended \in BOOLEAN
    /\ termed \in Daemons \cup {0}
    /\ stopperStarts \in BOOLEAN
    /\ cPhase \in {"idle", "probing", "reached", "failed_timeout"}
    /\ cStarting \in {"not_yet", "started", "replacing"}
    /\ cChild \in Daemons \cup {0}
    /\ cDeadline \in 0..(ClockMax + Start)
    /\ (cStarting = "started") = (cChild /= 0)
    /\ \A d \in Daemons : (dState[d] = "unborn") = (d >= nextDaemon)
    /\ \A d \in Daemons : Holds(d) = (lockHolder = d)
    /\ \A d \in Daemons : Timed(d) = (dUntil[d] /= 0)
    /\ \A d \in Daemons : (dState[d] = "serving") = (sockOwner = d)
    /\ termed /= 0 => dState[termed] = "dead"

Reaches == sockOwner /= 0
MaySpawn == cStarting = "not_yet" /\ lockHolder = 0 /\ nextDaemon <= MaxDaemons
ChildDied == cStarting = "started" /\ dState[cChild] \in {"refused", "dead"}

-----------------------------------------------------------------------------

DaemonIsAlone ==
    /\ dState[1] = "serving"
    /\ ~ended
    /\ ended' = TRUE
    /\ dState' = [dState EXCEPT ![1] = "draining"]
    /\ dUntil' = [dUntil EXCEPT ![1] = clock + Drain]
    /\ sockOwner' = 0
    /\ UNCHANGED <<clock, lockHolder, nextDaemon, termed, stopperStarts, cPhase, cStarting, cChild, cDeadline>>

DaemonLosesSocket ==
    /\ dState[1] = "serving"
    /\ ~ended
    /\ ended' = TRUE
    /\ dState' = [dState EXCEPT ![1] = "unsocketed"]
    /\ dUntil' = [dUntil EXCEPT ![1] = clock + Sweep]
    /\ sockOwner' = 0
    /\ UNCHANGED <<clock, lockHolder, nextDaemon, termed, stopperStarts, cPhase, cStarting, cChild, cDeadline>>

DaemonNoticesSocketGone(d) ==
    /\ dState[d] = "unsocketed"
    /\ dState' = [dState EXCEPT ![d] = "draining"]
    /\ dUntil' = [dUntil EXCEPT ![d] = clock + Drain]
    /\ UNCHANGED <<clock, lockHolder, sockOwner, nextDaemon, ended, termed, stopperStarts,
                   cPhase, cStarting, cChild, cDeadline>>

DaemonFinishesDrain(d) ==
    /\ dState[d] = "draining"
    /\ dState' = [dState EXCEPT ![d] = "dead"]
    /\ dUntil' = [dUntil EXCEPT ![d] = 0]
    /\ lockHolder' = 0
    /\ UNCHANGED <<clock, sockOwner, nextDaemon, ended, termed, stopperStarts,
                   cPhase, cStarting, cChild, cDeadline>>

DaemonClaims(d) ==
    /\ dState[d] = "spawned"
    /\ IF lockHolder = 0
       THEN /\ lockHolder' = d
            /\ dState' = [dState EXCEPT ![d] = "claimed"]
            /\ dUntil' = [dUntil EXCEPT ![d] = clock + ListensWithin]
       ELSE /\ dState' = [dState EXCEPT ![d] = "refused"]
            /\ UNCHANGED <<lockHolder, dUntil>>
    /\ UNCHANGED <<clock, sockOwner, nextDaemon, ended, termed, stopperStarts, cPhase, cStarting, cChild, cDeadline>>

DaemonListens(d) ==
    /\ dState[d] = "claimed"
    /\ dState' = [dState EXCEPT ![d] = "serving"]
    /\ dUntil' = [dUntil EXCEPT ![d] = 0]
    /\ sockOwner' = d
    /\ UNCHANGED <<clock, lockHolder, nextDaemon, ended, termed, stopperStarts,
                   cPhase, cStarting, cChild, cDeadline>>

ExternalSigterm(d) ==
    /\ Holds(d) \/ dState[d] = "spawned"
    /\ termed = 0
    /\ termed' = d
    /\ dState' = [dState EXCEPT ![d] = "dead"]
    /\ dUntil' = [dUntil EXCEPT ![d] = 0]
    /\ lockHolder' = IF lockHolder = d THEN 0 ELSE lockHolder
    /\ sockOwner' = IF sockOwner = d THEN 0 ELSE sockOwner
    /\ UNCHANGED <<clock, nextDaemon, ended, stopperStarts, cPhase, cStarting, cChild, cDeadline>>

StopperStartsAnother ==
    /\ termed /= 0
    /\ stopperStarts
    /\ nextDaemon <= MaxDaemons
    /\ stopperStarts' = FALSE
    /\ nextDaemon' = nextDaemon + 1
    /\ dState' = [dState EXCEPT ![nextDaemon] = "spawned"]
    /\ UNCHANGED <<clock, lockHolder, sockOwner, dUntil, ended, termed,
                   cPhase, cStarting, cChild, cDeadline>>

-----------------------------------------------------------------------------

ClientStarts ==
    /\ cPhase = "idle"
    /\ cPhase' = "probing"
    /\ cDeadline' = clock + Start
    /\ UNCHANGED <<clock, lockHolder, sockOwner, nextDaemon, dState, dUntil, ended, termed, stopperStarts,
                   cStarting, cChild>>

ClientReaches ==
    /\ cPhase = "probing"
    /\ Reaches
    /\ cPhase' = "reached"
    /\ UNCHANGED <<clock, lockHolder, sockOwner, nextDaemon, dState, dUntil, ended, termed, stopperStarts,
                   cStarting, cChild, cDeadline>>

ClientSpawns ==
    /\ cPhase = "probing"
    /\ ~Reaches
    /\ MaySpawn
    /\ nextDaemon' = nextDaemon + 1
    /\ dState' = [dState EXCEPT ![nextDaemon] = "spawned"]
    /\ cStarting' = "started"
    /\ cChild' = nextDaemon
    /\ UNCHANGED <<clock, lockHolder, sockOwner, dUntil, ended, termed, stopperStarts, cPhase, cDeadline>>

ClientHearsChildEnd ==
    /\ cPhase = "probing"
    /\ ~Reaches
    /\ ChildDied
    /\ cStarting' = IF dState[cChild] = "refused" THEN "not_yet" ELSE "replacing"
    /\ cChild' = 0
    /\ UNCHANGED <<clock, lockHolder, sockOwner, nextDaemon, dState, dUntil, ended, termed, stopperStarts,
                   cPhase, cDeadline>>

ClientReplacesStopped ==
    /\ cPhase = "probing"
    /\ ~Reaches
    /\ ReplaceStoppedLuned
    /\ cStarting = "replacing"
    /\ cStarting' = "not_yet"
    /\ UNCHANGED <<clock, lockHolder, sockOwner, nextDaemon, dState, dUntil, ended, termed, stopperStarts,
                   cPhase, cChild, cDeadline>>

ClientGivesUp ==
    /\ cPhase = "probing"
    /\ ~Reaches
    /\ clock >= cDeadline
    /\ cPhase' = "failed_timeout"
    /\ UNCHANGED <<clock, lockHolder, sockOwner, nextDaemon, dState, dUntil, ended, termed, stopperStarts,
                   cStarting, cChild, cDeadline>>

DaemonsMayWait ==
    \A d \in Daemons :
        /\ dState[d] /= "spawned"
        /\ dState[d] \in {"claimed", "unsocketed"} => clock < dUntil[d]
        /\ (dState[d] = "draining" /\ BoundDrain) => clock < dUntil[d]

ClientMayWait ==
    cPhase = "probing" =>
        /\ ~Reaches
        /\ ~MaySpawn
        /\ ~ChildDied
        /\ ~(ReplaceStoppedLuned /\ cStarting = "replacing")
        /\ clock < cDeadline

Tick ==
    /\ clock < ClockMax
    /\ DaemonsMayWait
    /\ ClientMayWait
    /\ clock' = clock + 1
    /\ UNCHANGED <<lockHolder, sockOwner, nextDaemon, dState, dUntil, ended, termed, stopperStarts,
                   cPhase, cStarting, cChild, cDeadline>>

-----------------------------------------------------------------------------

Next ==
    \/ DaemonIsAlone
    \/ DaemonLosesSocket
    \/ \E d \in Daemons : DaemonNoticesSocketGone(d)
    \/ \E d \in Daemons : DaemonFinishesDrain(d)
    \/ \E d \in Daemons : DaemonClaims(d)
    \/ \E d \in Daemons : DaemonListens(d)
    \/ \E d \in Daemons : ExternalSigterm(d)
    \/ StopperStartsAnother
    \/ ClientStarts
    \/ ClientReaches
    \/ ClientSpawns
    \/ ClientHearsChildEnd
    \/ ClientReplacesStopped
    \/ ClientGivesUp
    \/ Tick

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------

ClientNeverStarvedToTimeout == cPhase /= "failed_timeout"

=============================================================================
