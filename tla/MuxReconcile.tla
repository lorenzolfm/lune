--------------------------- MODULE MuxReconcile ---------------------------
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    Views,
    KeepMadeOnEnd,
    AlwaysWakeOwns,
    ReapTimedOutSpawn

VARIABLES
    clock,
    muxGen,
    muxLive,
    muxPending,
    storeViews,
    known,
    ownsWoken,
    ownsState,
    ownsGen,
    ownsSince,
    ownsToLayouts

vars == <<
    clock, muxGen, muxLive, muxPending,
    storeViews, known, ownsWoken,
    ownsState, ownsGen, ownsSince, ownsToLayouts
>>

Unknown == [present |-> FALSE, gen |-> 0, heard |-> "none", madeAt |-> 0]

Init ==
    /\ clock = 1
    /\ muxGen = 1
    /\ muxLive = [v \in Views |-> IF v = "v1" THEN 1 ELSE 0]
    /\ muxPending = {}
    /\ storeViews = {"v1"}
    /\ known = [v \in Views |->
            IF v = "v1"
            THEN [present |-> TRUE, gen |-> 1, heard |-> "seen", madeAt |-> 0]
            ELSE Unknown]
    /\ ownsWoken = FALSE
    /\ ownsState = "watching"
    /\ ownsGen = 1
    /\ ownsSince = 0
    /\ ownsToLayouts = << >>

TypeOK ==
    /\ clock \in 1..5
    /\ muxGen \in 0..2
    /\ muxLive \in [Views -> 0..2]
    /\ muxPending \subseteq [view : Views, gen : 1..2, timedOut : BOOLEAN]
    /\ storeViews \subseteq Views
    /\ known \in [Views -> [present : BOOLEAN, gen : 0..2, heard : {"none", "seen", "made"}, madeAt : 0..5]]
    /\ \A v \in Views : known[v].present \/ known[v] = Unknown
    /\ ownsWoken \in BOOLEAN
    /\ ownsState \in {"sleeping", "watching"}
    /\ ownsGen \in 0..2
    /\ ownsSince \in 0..5
    /\ ownsToLayouts \in Seq([kind : {"emptied", "crashed"}, since : 0..5])
    /\ Len(ownsToLayouts) <= 2

-----------------------------------------------------------------------------

Mux1Empties ==
    /\ muxGen = 1
    /\ muxLive["v1"] = 1
    /\ muxPending = {}
    /\ muxLive' = [muxLive EXCEPT !["v1"] = 0]
    /\ muxGen' = 0
    /\ UNCHANGED <<clock, muxPending, storeViews, known, ownsWoken,
                   ownsState, ownsGen, ownsSince, ownsToLayouts>>

Mux1Crashes ==
    /\ muxGen = 1
    /\ muxLive["v1"] = 1
    /\ muxPending = {}
    /\ muxLive' = [v \in Views |-> IF muxLive[v] = 1 THEN 0 ELSE muxLive[v]]
    /\ muxGen' = 0
    /\ UNCHANGED <<clock, muxPending, storeViews, known, ownsWoken,
                   ownsState, ownsGen, ownsSince, ownsToLayouts>>

OwnsHearsEmptied ==
    /\ ownsState = "watching"
    /\ ownsGen = 1
    /\ muxGen /= 1
    /\ muxLive["v1"] = 0
    /\ Len(ownsToLayouts) < 2
    /\ ownsToLayouts' = Append(ownsToLayouts, [kind |-> "emptied", since |-> ownsSince])
    /\ ownsState' = "sleeping"
    /\ ownsGen' = 0
    /\ UNCHANGED <<clock, muxGen, muxLive, muxPending, storeViews, known, ownsWoken, ownsSince>>

OwnsHearsCrashed ==
    /\ ownsState = "watching"
    /\ ownsGen = 1
    /\ muxGen /= 1
    /\ muxLive["v1"] = 0
    /\ Len(ownsToLayouts) < 2
    /\ ownsToLayouts' = Append(ownsToLayouts, [kind |-> "crashed", since |-> ownsSince])
    /\ ownsState' = "sleeping"
    /\ ownsGen' = 0
    /\ UNCHANGED <<clock, muxGen, muxLive, muxPending, storeViews, known, ownsWoken, ownsSince>>

-----------------------------------------------------------------------------

LayoutsOpenV2Success ==
    /\ "v2" \notin storeViews
    /\ muxLive["v2"] = 0
    /\ ~(\E p \in muxPending : p.view = "v2")
    /\ clock < 5
    /\ LET newGen == IF muxGen = 0 THEN 2 ELSE muxGen
           heardNone == ~(\E u \in Views : known[u].present /\ known[u].heard = "seen")
           t == clock + 1
       IN
        /\ clock' = t
        /\ muxGen' = newGen
        /\ muxLive' = [muxLive EXCEPT !["v2"] = newGen]
        /\ storeViews' = storeViews \cup {"v2"}
        /\ known' = [known EXCEPT !["v2"] = [present |-> TRUE, gen |-> newGen, heard |-> "made", madeAt |-> t]]
        /\ ownsWoken' = IF AlwaysWakeOwns \/ heardNone THEN TRUE ELSE ownsWoken
    /\ UNCHANGED <<muxPending, ownsState, ownsGen, ownsSince, ownsToLayouts>>

LayoutsOpenV2Timeout ==
    /\ "v2" \notin storeViews
    /\ muxLive["v2"] = 0
    /\ ~(\E p \in muxPending : p.view = "v2")
    /\ clock < 5
    /\ LET newGen == IF muxGen = 0 THEN 2 ELSE muxGen IN
        /\ clock' = clock + 1
        /\ muxGen' = newGen
        /\ muxPending' = muxPending \cup {[view |-> "v2", gen |-> newGen, timedOut |-> TRUE]}
    /\ UNCHANGED <<muxLive, storeViews, known, ownsWoken, ownsState, ownsGen, ownsSince, ownsToLayouts>>

MuxFinishPendingSpawn(p) ==
    /\ p \in muxPending
    /\ muxPending' = muxPending \ {p}
    /\ IF muxGen = p.gen /\ ~(ReapTimedOutSpawn /\ p.timedOut)
       THEN muxLive' = [muxLive EXCEPT ![p.view] = p.gen]
       ELSE UNCHANGED muxLive
    /\ UNCHANGED <<clock, muxGen, storeViews, known, ownsWoken,
                   ownsState, ownsGen, ownsSince, ownsToLayouts>>

-----------------------------------------------------------------------------

LayoutsHandleOwnsMsg ==
    /\ Len(ownsToLayouts) > 0
    /\ LET msg == Head(ownsToLayouts) IN
        /\ ownsToLayouts' = Tail(ownsToLayouts)
        /\ LET ended(u) == known[u].present /\ (known[u].heard = "seen" \/ known[u].madeAt < msg.since)
               kept(u) == KeepMadeOnEnd /\ known[u].present /\ known[u].heard = "made" /\ known[u].madeAt >= msg.since
           IN
            /\ storeViews' = IF msg.kind = "emptied" THEN storeViews \ {u \in Views : ended(u)} ELSE storeViews
            /\ known' = [u \in Views |-> IF kept(u) THEN known[u] ELSE Unknown]
    /\ UNCHANGED <<clock, muxGen, muxLive, muxPending, ownsWoken, ownsState, ownsGen, ownsSince>>

-----------------------------------------------------------------------------

Next ==
    \/ Mux1Empties
    \/ Mux1Crashes
    \/ OwnsHearsEmptied
    \/ OwnsHearsCrashed
    \/ LayoutsOpenV2Success
    \/ LayoutsOpenV2Timeout
    \/ \E p \in muxPending : MuxFinishPendingSpawn(p)
    \/ LayoutsHandleOwnsMsg

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------

LiveMadeNotWiped ==
    \A v \in Views :
        (v \in storeViews /\ muxGen > 0 /\ muxLive[v] = muxGen) => known[v].present

NoOrphanedMuxTerminal ==
    \A v \in Views :
        (muxGen > 0 /\ muxLive[v] = muxGen) => (v \in storeViews)

NoMissedOwnsWake ==
    (ownsState = "sleeping" /\ muxGen = 2 /\ muxLive["v2"] = 2 /\ known["v2"].present)
        => ownsWoken = TRUE

=============================================================================
