--------------------------- MODULE DaemonStartup ---------------------------
EXTENDS Naturals

CONSTANTS
    Clients,
    DropClaimBeforeDrain,
    ResetStoppedOnRetry

VARIABLES
    clock,
    lockHolder,
    sockOwner,
    nextDaemon,
    dState,
    dBuild,
    dDrainUntil,
    termed,
    cPhase,
    cBuild,
    cStarting,
    cChild,
    cDeadline

vars == <<
    clock, lockHolder, sockOwner,
    nextDaemon, dState, dBuild, dDrainUntil, termed,
    cPhase, cBuild, cStarting, cChild, cDeadline
>>

Daemons == 1..3

Init ==
    /\ clock = 0
    /\ lockHolder = 1
    /\ sockOwner = 1
    /\ nextDaemon = 2
    /\ dState = [d \in Daemons |-> IF d = 1 THEN "serving" ELSE "unborn"]
    /\ dBuild = [d \in Daemons |-> IF d = 1 THEN 2 ELSE 0]
    /\ dDrainUntil = [d \in Daemons |-> 0]
    /\ termed = 0
    /\ cPhase = [c \in Clients |-> "idle"]
    /\ cBuild = [c \in Clients |-> 2]
    /\ cStarting = [c \in Clients |-> "not_yet"]
    /\ cChild = [c \in Clients |-> 0]
    /\ cDeadline = [c \in Clients |-> 0]

TypeOK ==
    /\ clock \in 0..6
    /\ lockHolder \in 0..3
    /\ sockOwner \in 0..3
    /\ nextDaemon \in 1..4
    /\ dState \in [Daemons -> {"unborn", "starting", "serving", "draining", "dead"}]
    /\ dBuild \in [Daemons -> 0..3]
    /\ dDrainUntil \in [Daemons -> 0..5]
    /\ termed \in 0..2
    /\ cPhase \in [Clients -> {"idle", "probing", "reached", "failed_timeout"}]
    /\ cBuild \in [Clients -> 0..3]
    /\ cStarting \in [Clients -> {"not_yet", "started", "stopped"}]
    /\ cChild \in [Clients -> 0..3]
    /\ cDeadline \in [Clients -> 0..11]
    /\ \A c \in Clients : (cStarting[c] = "started") = (cChild[c] /= 0)
    /\ \A d \in Daemons : (dState[d] = "unborn") = (d >= nextDaemon)
    /\ lockHolder /= 0 => dState[lockHolder] \in {"serving", "draining"}
    /\ sockOwner /= 0 => (sockOwner = lockHolder /\ dState[sockOwner] = "serving")
    /\ termed /= 0 => dState[termed] = "dead"

Reaches(c) ==
    /\ sockOwner /= 0
    /\ dBuild[sockOwner] = cBuild[c]

MaySpawn(c) ==
    /\ cStarting[c] = "not_yet"
    /\ lockHolder = 0
    /\ nextDaemon <= 3

ChildDied(c) ==
    /\ cStarting[c] = "started"
    /\ dState[cChild[c]] = "dead"

-----------------------------------------------------------------------------

DaemonBeginDrain(d) ==
    /\ d = 1
    /\ dState[d] = "serving"
    /\ clock = 0
    /\ dState' = [dState EXCEPT ![d] = "draining"]
    /\ dDrainUntil' = [dDrainUntil EXCEPT ![d] = clock + 5]
    /\ sockOwner' = IF sockOwner = d THEN 0 ELSE sockOwner
    /\ lockHolder' = IF DropClaimBeforeDrain /\ lockHolder = d THEN 0 ELSE lockHolder
    /\ UNCHANGED <<clock, nextDaemon, dBuild, termed, cPhase, cBuild, cStarting, cChild, cDeadline>>

DaemonFinishDrain(d) ==
    /\ d \in Daemons
    /\ dState[d] = "draining"
    /\ clock >= dDrainUntil[d]
    /\ dState' = [dState EXCEPT ![d] = "dead"]
    /\ lockHolder' = IF lockHolder = d THEN 0 ELSE lockHolder
    /\ UNCHANGED <<clock, sockOwner, nextDaemon, dBuild, dDrainUntil, termed,
                   cPhase, cBuild, cStarting, cChild, cDeadline>>

DaemonTryClaimAndBind(d) ==
    /\ d \in Daemons
    /\ dState[d] = "starting"
    /\ IF lockHolder = 0
       THEN /\ lockHolder' = d
            /\ sockOwner' = d
            /\ dState' = [dState EXCEPT ![d] = "serving"]
       ELSE /\ dState' = [dState EXCEPT ![d] = "dead"]
            /\ UNCHANGED <<lockHolder, sockOwner>>
    /\ UNCHANGED <<clock, nextDaemon, dBuild, dDrainUntil, termed,
                   cPhase, cBuild, cStarting, cChild, cDeadline>>

ExternalSigtermDaemon(d) ==
    /\ d \in {1, 2}
    /\ dState[d] = "serving"
    /\ termed = 0
    /\ dState' = [dState EXCEPT ![d] = "dead"]
    /\ termed' = d
    /\ lockHolder' = IF lockHolder = d THEN 0 ELSE lockHolder
    /\ sockOwner' = IF sockOwner = d THEN 0 ELSE sockOwner
    /\ UNCHANGED <<clock, nextDaemon, dBuild, dDrainUntil,
                   cPhase, cBuild, cStarting, cChild, cDeadline>>

-----------------------------------------------------------------------------

ClientStart(c) ==
    /\ c \in Clients
    /\ cPhase[c] = "idle"
    /\ cPhase' = [cPhase EXCEPT ![c] = "probing"]
    /\ cDeadline' = [cDeadline EXCEPT ![c] = clock + 5]
    /\ UNCHANGED <<clock, lockHolder, sockOwner, nextDaemon, dState, dBuild, dDrainUntil, termed,
                   cBuild, cStarting, cChild>>

ClientStep(c) ==
    /\ c \in Clients
    /\ cPhase[c] = "probing"
    /\ IF Reaches(c)
       THEN /\ cPhase' = [cPhase EXCEPT ![c] = "reached"]
            /\ UNCHANGED <<nextDaemon, dState, dBuild, cStarting, cChild>>
       ELSE
            IF MaySpawn(c)
            THEN LET d == nextDaemon IN
                  /\ nextDaemon' = nextDaemon + 1
                  /\ dState' = [dState EXCEPT ![d] = "starting"]
                  /\ dBuild' = [dBuild EXCEPT ![d] = cBuild[c]]
                  /\ cStarting' = [cStarting EXCEPT ![c] = "started"]
                  /\ cChild' = [cChild EXCEPT ![c] = d]
                  /\ cPhase' = cPhase
            ELSE IF ChildDied(c)
            THEN /\ IF termed = cChild[c]
                    THEN cStarting' = [cStarting EXCEPT ![c] = IF ResetStoppedOnRetry THEN "not_yet" ELSE "stopped"]
                    ELSE cStarting' = [cStarting EXCEPT ![c] = "not_yet"]
                 /\ cChild' = [cChild EXCEPT ![c] = 0]
                 /\ cPhase' = IF clock >= cDeadline[c] THEN [cPhase EXCEPT ![c] = "failed_timeout"] ELSE cPhase
                 /\ UNCHANGED <<nextDaemon, dState, dBuild>>
            ELSE /\ IF clock >= cDeadline[c]
                    THEN cPhase' = [cPhase EXCEPT ![c] = "failed_timeout"]
                    ELSE cPhase' = cPhase
                 /\ UNCHANGED <<nextDaemon, dState, dBuild, cStarting, cChild>>
    /\ UNCHANGED <<clock, lockHolder, sockOwner, dDrainUntil, termed, cBuild, cDeadline>>

Tick ==
    /\ clock < 6
    /\ \A d \in Daemons : dState[d] /= "starting"
    /\ \A c \in Clients :
        cPhase[c] = "probing" =>
            /\ ~Reaches(c)
            /\ ~MaySpawn(c)
            /\ ~ChildDied(c)
    /\ clock' = clock + 1
    /\ UNCHANGED <<lockHolder, sockOwner, nextDaemon, dState, dBuild, dDrainUntil, termed,
                   cPhase, cBuild, cStarting, cChild, cDeadline>>

-----------------------------------------------------------------------------

Next ==
    \/ \E d \in Daemons : DaemonBeginDrain(d)
    \/ \E d \in Daemons : DaemonFinishDrain(d)
    \/ \E d \in Daemons : DaemonTryClaimAndBind(d)
    \/ \E d \in Daemons : ExternalSigtermDaemon(d)
    \/ \E c \in Clients : ClientStart(c)
    \/ \E c \in Clients : ClientStep(c)
    \/ Tick

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------

ClientNeverStarvedToTimeout ==
    \A c \in Clients : cPhase[c] /= "failed_timeout"

=============================================================================
