--------------------------- MODULE MuxReconcile ---------------------------
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    Views,
    KeepMadeOnEnd,
    AlwaysWakeOwns,
    ReapTimedOutSpawn,
    CloseUnheldMade

VARIABLES
    clock,
    muxGen,
    muxLive,
    muxPending,
    storeViews,
    known,
    ownsWoken,
    ownsState,
    ownsToLayouts,
    calling,
    madeAnswer,
    reaping

vars == <<
    clock, muxGen, muxLive, muxPending,
    storeViews, known, ownsWoken,
    ownsState, ownsToLayouts,
    calling, madeAnswer, reaping
>>

Unknown == [heard |-> "none"]

Known ==
    {Unknown}
        \cup [gen : 1..2, heard : {"seen"}]
        \cup [gen : 1..2, heard : {"made"}, madeAt : 1..5]

NoAnswer == [heard |-> "none"]

Answers ==
    {NoAnswer}
        \cup [heard : {"made"}, gen : 1..2, madeAt : 1..5]
        \cup [heard : {"failed"}]

OwnsSince == 0

Init ==
    /\ clock = 1
    /\ muxGen = 1
    /\ muxLive = [v \in Views |-> IF v = "v1" THEN 1 ELSE 0]
    /\ muxPending = {}
    /\ storeViews = {"v1"}
    /\ known = [v \in Views |->
            IF v = "v1"
            THEN [gen |-> 1, heard |-> "seen"]
            ELSE Unknown]
    /\ ownsWoken = FALSE
    /\ ownsState = "watching"
    /\ ownsToLayouts = << >>
    /\ calling = FALSE
    /\ madeAnswer = NoAnswer
    /\ reaping = FALSE

TypeOK ==
    /\ clock \in 1..5
    /\ muxGen \in 0..2
    /\ muxLive \in [Views -> 0..2]
    /\ muxPending \subseteq [view : Views, gen : 1..2, timedOut : BOOLEAN]
    /\ storeViews \subseteq Views
    /\ known \in [Views -> Known]
    /\ ownsWoken \in BOOLEAN
    /\ ownsState \in {"sleeping", "watching"}
    /\ ownsToLayouts \in Seq([kind : {"emptied", "crashed"}, since : 0..5])
    /\ Len(ownsToLayouts) <= 2
    /\ calling \in BOOLEAN
    /\ madeAnswer \in Answers
    /\ reaping \in BOOLEAN

-----------------------------------------------------------------------------

Mux1Empties ==
    /\ muxGen = 1
    /\ muxLive["v1"] = 1
    /\ muxPending = {}
    /\ muxLive' = [muxLive EXCEPT !["v1"] = 0]
    /\ muxGen' = 0
    /\ UNCHANGED <<clock, muxPending, storeViews, known, ownsWoken,
                   ownsState, ownsToLayouts, calling, madeAnswer, reaping>>

Mux1Crashes ==
    /\ muxGen = 1
    /\ muxLive["v1"] = 1
    /\ muxPending = {}
    /\ muxLive' = [v \in Views |-> IF muxLive[v] = 1 THEN 0 ELSE muxLive[v]]
    /\ muxGen' = 0
    /\ UNCHANGED <<clock, muxPending, storeViews, known, ownsWoken,
                   ownsState, ownsToLayouts, calling, madeAnswer, reaping>>

OwnsHearsEmptied ==
    /\ ownsState = "watching"
    /\ muxGen /= 1
    /\ muxLive["v1"] = 0
    /\ Len(ownsToLayouts) < 2
    /\ ownsToLayouts' = Append(ownsToLayouts, [kind |-> "emptied", since |-> OwnsSince])
    /\ ownsState' = "sleeping"
    /\ UNCHANGED <<clock, muxGen, muxLive, muxPending, storeViews, known, ownsWoken,
                   calling, madeAnswer, reaping>>

OwnsHearsCrashed ==
    /\ ownsState = "watching"
    /\ muxGen /= 1
    /\ muxLive["v1"] = 0
    /\ Len(ownsToLayouts) < 2
    /\ ownsToLayouts' = Append(ownsToLayouts, [kind |-> "crashed", since |-> OwnsSince])
    /\ ownsState' = "sleeping"
    /\ UNCHANGED <<clock, muxGen, muxLive, muxPending, storeViews, known, ownsWoken,
                   calling, madeAnswer, reaping>>

-----------------------------------------------------------------------------

LayoutsAskV2 ==
    /\ "v2" \notin storeViews
    /\ muxLive["v2"] = 0
    /\ ~(\E p \in muxPending : p.view = "v2")
    /\ ~calling
    /\ madeAnswer = NoAnswer
    /\ ~reaping
    /\ storeViews' = storeViews \cup {"v2"}
    /\ calling' = TRUE
    /\ UNCHANGED <<clock, muxGen, muxLive, muxPending, known, ownsWoken,
                   ownsState, ownsToLayouts, madeAnswer, reaping>>

MuxMakesV2 ==
    /\ calling
    /\ clock < 5
    /\ LET newGen == IF muxGen = 0 THEN 2 ELSE muxGen
           t == clock + 1
       IN
        /\ clock' = t
        /\ muxGen' = newGen
        /\ muxLive' = [muxLive EXCEPT !["v2"] = newGen]
        /\ madeAnswer' = [heard |-> "made", gen |-> newGen, madeAt |-> t]
    /\ calling' = FALSE
    /\ UNCHANGED <<muxPending, storeViews, known, ownsWoken, ownsState, ownsToLayouts, reaping>>

MuxTimesOutV2 ==
    /\ calling
    /\ clock < 5
    /\ LET newGen == IF muxGen = 0 THEN 2 ELSE muxGen IN
        /\ clock' = clock + 1
        /\ muxGen' = newGen
        /\ muxPending' = muxPending \cup {[view |-> "v2", gen |-> newGen, timedOut |-> TRUE]}
    /\ madeAnswer' = [heard |-> "failed"]
    /\ calling' = FALSE
    /\ UNCHANGED <<muxLive, storeViews, known, ownsWoken, ownsState, ownsToLayouts, reaping>>

MuxFinishPendingSpawn(p) ==
    /\ p \in muxPending
    /\ muxPending' = muxPending \ {p}
    /\ IF muxGen = p.gen /\ ~(ReapTimedOutSpawn /\ p.timedOut)
       THEN muxLive' = [muxLive EXCEPT ![p.view] = p.gen]
       ELSE UNCHANGED muxLive
    /\ UNCHANGED <<clock, muxGen, storeViews, known, ownsWoken,
                   ownsState, ownsToLayouts, calling, madeAnswer, reaping>>

-----------------------------------------------------------------------------

LayoutsHearsMadeV2 ==
    /\ madeAnswer.heard = "made"
    /\ madeAnswer' = NoAnswer
    /\ IF "v2" \in storeViews
       THEN LET heardNone == ~(\E u \in Views : known[u].heard = "seen") IN
            /\ known' = [known EXCEPT !["v2"] =
                    [gen |-> madeAnswer.gen, heard |-> "made", madeAt |-> madeAnswer.madeAt]]
            /\ ownsWoken' = IF AlwaysWakeOwns \/ heardNone THEN TRUE ELSE ownsWoken
            /\ UNCHANGED reaping
       ELSE /\ reaping' = CloseUnheldMade
            /\ UNCHANGED <<known, ownsWoken>>
    /\ UNCHANGED <<clock, muxGen, muxLive, muxPending, storeViews,
                   ownsState, ownsToLayouts, calling>>

LayoutsHearsUnmadeV2 ==
    /\ madeAnswer.heard = "failed"
    /\ madeAnswer' = NoAnswer
    /\ storeViews' = storeViews \ {"v2"}
    /\ UNCHANGED <<clock, muxGen, muxLive, muxPending, known, ownsWoken,
                   ownsState, ownsToLayouts, calling, reaping>>

LayoutsDropsV2 ==
    /\ "v2" \in storeViews
    /\ calling \/ madeAnswer /= NoAnswer
    /\ storeViews' = storeViews \ {"v2"}
    /\ UNCHANGED <<clock, muxGen, muxLive, muxPending, known, ownsWoken,
                   ownsState, ownsToLayouts, calling, madeAnswer, reaping>>

MuxReapsV2 ==
    /\ reaping
    /\ reaping' = FALSE
    /\ muxLive' = [muxLive EXCEPT !["v2"] = 0]
    /\ UNCHANGED <<clock, muxGen, muxPending, storeViews, known, ownsWoken,
                   ownsState, ownsToLayouts, calling, madeAnswer>>

-----------------------------------------------------------------------------

LayoutsHandleOwnsMsg ==
    /\ Len(ownsToLayouts) > 0
    /\ LET msg == Head(ownsToLayouts) IN
        /\ ownsToLayouts' = Tail(ownsToLayouts)
        /\ LET ended(u) == known[u].heard = "seen" \/ (known[u].heard = "made" /\ known[u].madeAt < msg.since)
               kept(u) == KeepMadeOnEnd /\ known[u].heard = "made" /\ known[u].madeAt >= msg.since
           IN
            /\ storeViews' = IF msg.kind = "emptied" THEN storeViews \ {u \in Views : ended(u)} ELSE storeViews
            /\ known' = [u \in Views |-> IF kept(u) THEN known[u] ELSE Unknown]
    /\ UNCHANGED <<clock, muxGen, muxLive, muxPending, ownsWoken, ownsState,
                   calling, madeAnswer, reaping>>

-----------------------------------------------------------------------------

Next ==
    \/ Mux1Empties
    \/ Mux1Crashes
    \/ OwnsHearsEmptied
    \/ OwnsHearsCrashed
    \/ LayoutsAskV2
    \/ MuxMakesV2
    \/ MuxTimesOutV2
    \/ \E p \in muxPending : MuxFinishPendingSpawn(p)
    \/ LayoutsHearsMadeV2
    \/ LayoutsHearsUnmadeV2
    \/ LayoutsDropsV2
    \/ MuxReapsV2
    \/ LayoutsHandleOwnsMsg

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------

Unheard(v) == v = "v2" /\ madeAnswer.heard = "made"

LiveMadeNotWiped ==
    \A v \in Views :
        (v \in storeViews /\ muxGen > 0 /\ muxLive[v] = muxGen)
            => (known[v].heard /= "none" \/ Unheard(v))

NoOrphanedMuxTerminal ==
    \A v \in Views :
        (muxGen > 0 /\ muxLive[v] = muxGen)
            => (v \in storeViews \/ Unheard(v) \/ (v = "v2" /\ reaping))

NoMissedOwnsWake ==
    (ownsState = "sleeping" /\ muxGen = 2 /\ muxLive["v2"] = 2 /\ known["v2"].heard /= "none")
        => ownsWoken = TRUE

=============================================================================
