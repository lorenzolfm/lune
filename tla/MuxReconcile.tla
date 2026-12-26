--------------------------- MODULE MuxReconcile ---------------------------
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    Views,
    MaxClock,
    KeepMadeOnEnd,
    DropMadeBeforeWatch,
    AlwaysWakeOwns,
    ReapTimedOutSpawn,
    CloseUnheldMade,
    EndMadeNeverListed

VARIABLES
    clock,
    mux,
    live,
    placedAt,
    pending,
    unopened,
    store,
    known,
    owns,
    woken,
    heard,
    last,
    call,
    answer,
    reaping

vars == <<
    clock, mux, live, placedAt, pending, unopened, store, known,
    owns, woken, heard, last, call, answer, reaping
>>

Clocks == 0..MaxClock
Muxes == {1, 2}
Unknown == [is |-> "unknown", mux |-> 0, at |-> 0]
Seen(m) == [is |-> "seen", mux |-> m, at |-> 0]
Made(m, at) == [is |-> "made", mux |-> m, at |-> at]
NoCall == [view |-> "none", restores |-> FALSE]
NoListing == [mux |-> 0, upTo |-> 0, views |-> {}]
NoAnswer == [is |-> "none", view |-> "none", restores |-> FALSE, mux |-> 0, at |-> 0]
Asleep == [watches |-> 0, since |-> 0, told |-> NoListing]

Listings == [mux : Muxes, upTo : Clocks, views : SUBSET Views]
KnownAs ==
    {Unknown}
    \cup [is : {"seen"}, mux : Muxes, at : {0}]
    \cup [is : {"made"}, mux : Muxes, at : 1..MaxClock]
Messages ==
    [says : {"listed"}, since : Clocks, listing : Listings]
    \cup [says : {"emptied", "went"}, since : Clocks, listing : {NoListing}]
Answers ==
    {NoAnswer}
    \cup [is : {"made"}, view : Views, restores : BOOLEAN, mux : Muxes, at : 1..MaxClock]
    \cup [is : {"failed"}, view : Views, restores : BOOLEAN, mux : {0}, at : {0}]

Making(v) == call.view = v \/ answer.view = v
Unheard(v) == answer.is = "made" /\ answer.view = v
MayCall == call = NoCall /\ answer = NoAnswer /\ reaping = "none"
NextMux == IF mux.runs = 0 THEN 2 ELSE mux.runs
MuxLeftWith(stay, starting) ==
    IF mux.runs = 1 /\ stay = {} /\ starting = {} THEN [runs |-> 0, ended |-> "emptied"] ELSE mux
ListingNow == [mux |-> mux.runs, upTo |-> placedAt, views |-> live]

Init ==
    /\ clock = 1
    /\ mux = [runs |-> 1, ended |-> "no"]
    /\ live = {"v1"}
    /\ placedAt = 0
    /\ pending = {}
    /\ unopened = Views \ {"v1"}
    /\ store = {"v1"}
    /\ known = [v \in Views |-> IF v = "v1" THEN Seen(1) ELSE Unknown]
    /\ last = [mux |-> 1, upTo |-> 0, views |-> {"v1"}]
    /\ owns = [watches |-> 1, since |-> 0, told |-> last]
    /\ woken = FALSE
    /\ heard = << >>
    /\ call = NoCall
    /\ answer = NoAnswer
    /\ reaping = "none"

TypeOK ==
    /\ clock \in 1..MaxClock
    /\ mux \in [runs : 0..2, ended : {"no", "emptied", "crashed"}]
    /\ (mux.runs = 1) = (mux.ended = "no")
    /\ live \subseteq Views
    /\ mux.runs = 0 => live \cup pending = {}
    /\ mux.runs = 1 => live \cup pending /= {}
    /\ placedAt \in Clocks
    /\ pending \subseteq Views
    /\ unopened \subseteq Views
    /\ store \subseteq Views
    /\ store \cap unopened = {}
    /\ known \in [Views -> KnownAs]
    /\ last \in {NoListing} \cup Listings
    /\ owns \in {Asleep} \cup [watches : Muxes, since : Clocks, told : Listings]
    /\ owns.told.mux = owns.watches
    /\ woken \in BOOLEAN
    /\ heard \in Seq(Messages)
    /\ Len(heard) <= 2
    /\ call \in {NoCall} \cup [view : Views, restores : BOOLEAN]
    /\ answer \in Answers
    /\ reaping \in Views \cup {"none"}
    /\ call /= NoCall => answer = NoAnswer /\ reaping = "none"
    /\ answer /= NoAnswer => reaping = "none"

-----------------------------------------------------------------------------

Mux1LosesTerminal(v) ==
    /\ mux.runs = 1
    /\ v \in live
    /\ live' = live \ {v}
    /\ mux' = MuxLeftWith(live \ {v}, pending)
    /\ UNCHANGED <<clock, placedAt, pending, unopened, store, known, owns, woken, heard, last, call,
                   answer, reaping>>

Mux1Crashes ==
    /\ mux.runs = 1
    /\ mux' = [runs |-> 0, ended |-> "crashed"]
    /\ live' = {}
    /\ pending' = {}
    /\ UNCHANGED <<clock, placedAt, unopened, store, known, owns, woken, heard, last, call, answer,
                   reaping>>

OwnsHearsListing ==
    /\ owns.watches /= 0
    /\ owns.watches = mux.runs
    /\ owns.told /= ListingNow
    /\ Len(heard) < 2
    /\ owns' = [owns EXCEPT !.told = ListingNow]
    /\ heard' = Append(heard, [says |-> "listed", since |-> owns.since, listing |-> ListingNow])
    /\ UNCHANGED <<clock, mux, live, placedAt, pending, unopened, store, known, woken, last, call,
                   answer, reaping>>

OwnsHearsEnd ==
    /\ owns.watches = 1
    /\ mux.runs /= 1
    /\ Len(heard) < 2
    /\ owns' = Asleep
    /\ heard' = Append(heard,
        [says |-> IF mux.ended = "emptied" THEN "emptied" ELSE "went",
         since |-> owns.since, listing |-> NoListing])
    /\ UNCHANGED <<clock, mux, live, placedAt, pending, unopened, store, known, woken, last, call,
                   answer, reaping>>

OwnsWakes ==
    /\ owns.watches = 0
    /\ woken
    /\ clock < MaxClock
    /\ Len(heard) < 2
    /\ woken' = FALSE
    /\ clock' = clock + 1
    /\ IF mux.runs /= 0
       THEN /\ owns' = [watches |-> mux.runs, since |-> clock + 1, told |-> ListingNow]
            /\ heard' = Append(heard, [says |-> "listed", since |-> clock + 1, listing |-> ListingNow])
       ELSE /\ heard' = Append(heard, [says |-> "went", since |-> clock + 1, listing |-> NoListing])
            /\ UNCHANGED owns
    /\ UNCHANGED <<mux, live, placedAt, pending, unopened, store, known, last, call, answer, reaping>>

-----------------------------------------------------------------------------

LayoutsOpens(v) ==
    /\ MayCall
    /\ v \in unopened
    /\ unopened' = unopened \ {v}
    /\ store' = store \cup {v}
    /\ call' = [view |-> v, restores |-> FALSE]
    /\ UNCHANGED <<clock, mux, live, placedAt, pending, known, owns, woken, heard, last, answer,
                   reaping>>

LayoutsRestores(v) ==
    /\ MayCall
    /\ v \in store
    /\ known[v] = Unknown
    /\ clock < MaxClock
    /\ IF v \in live
       THEN /\ clock' = clock + 1
            /\ known' = [known EXCEPT ![v] = Made(mux.runs, clock + 1)]
            /\ woken' = TRUE
            /\ UNCHANGED call
       ELSE /\ call' = [view |-> v, restores |-> TRUE]
            /\ UNCHANGED <<clock, known, woken>>
    /\ UNCHANGED <<mux, live, placedAt, pending, unopened, store, owns, heard, last, answer, reaping>>

MuxMakes ==
    /\ call /= NoCall
    /\ clock < MaxClock
    /\ clock' = clock + 1
    /\ mux' = [mux EXCEPT !.runs = NextMux]
    /\ live' = live \cup {call.view}
    /\ placedAt' = clock + 1
    /\ answer' = [is |-> "made", view |-> call.view, restores |-> call.restores,
                  mux |-> NextMux, at |-> clock + 1]
    /\ call' = NoCall
    /\ UNCHANGED <<pending, unopened, store, known, owns, woken, heard, last, reaping>>

MuxTimesOut ==
    /\ call /= NoCall
    /\ mux' = [mux EXCEPT !.runs = NextMux]
    /\ pending' = pending \cup {call.view}
    /\ answer' = [is |-> "failed", view |-> call.view, restores |-> call.restores, mux |-> 0, at |-> 0]
    /\ call' = NoCall
    /\ UNCHANGED <<clock, live, placedAt, unopened, store, known, owns, woken, heard, last, reaping>>

MuxFinishesTimedOutSpawn(v) ==
    /\ v \in pending
    /\ pending' = pending \ {v}
    /\ IF ReapTimedOutSpawn
       THEN /\ UNCHANGED live
            /\ mux' = MuxLeftWith(live, pending \ {v})
       ELSE /\ live' = live \cup {v}
            /\ UNCHANGED mux
    /\ UNCHANGED <<clock, placedAt, unopened, store, known, owns, woken, heard, last, call, answer,
                   reaping>>

-----------------------------------------------------------------------------

Missed(listing, m, at, v) ==
    EndMadeNeverListed /\ listing.mux = m /\ listing.upTo >= at /\ v \notin listing.views

LayoutsHearsMade ==
    /\ answer.is = "made"
    /\ answer' = NoAnswer
    /\ LET v == answer.view
           noneSeen == \A u \in Views : known[u].is /= "seen"
           listed == last.mux = answer.mux /\ v \in last.views
       IN
        IF v \in store /\ known[v] = Unknown
        THEN /\ IF Missed(last, answer.mux, answer.at, v)
                THEN /\ store' = store \ {v}
                     /\ UNCHANGED known
                ELSE /\ known' = [known EXCEPT ![v] =
                            IF listed THEN Seen(answer.mux) ELSE Made(answer.mux, answer.at)]
                     /\ UNCHANGED store
             /\ woken' = (woken \/ AlwaysWakeOwns \/ noneSeen)
             /\ UNCHANGED reaping
        ELSE /\ reaping' = IF v \in store \/ CloseUnheldMade THEN v ELSE "none"
             /\ UNCHANGED <<store, known, woken>>
    /\ UNCHANGED <<clock, mux, live, placedAt, pending, unopened, owns, heard, last, call>>

LayoutsHearsUnmade ==
    /\ answer.is = "failed"
    /\ answer' = NoAnswer
    /\ store' = IF answer.restores THEN store ELSE store \ {answer.view}
    /\ UNCHANGED <<clock, mux, live, placedAt, pending, unopened, known, owns, woken, heard, last,
                   call, reaping>>

LayoutsDropsViewBeingMade ==
    /\ \E v \in store :
        /\ Making(v)
        /\ store' = store \ {v}
    /\ UNCHANGED <<clock, mux, live, placedAt, pending, unopened, known, owns, woken, heard, last,
                   call, answer, reaping>>

MuxReaps ==
    /\ reaping /= "none"
    /\ live' = live \ {reaping}
    /\ mux' = MuxLeftWith(live \ {reaping}, pending)
    /\ reaping' = "none"
    /\ UNCHANGED <<clock, placedAt, pending, unopened, store, known, owns, woken, heard, last,
                   call, answer>>

LayoutsHearsOwns ==
    /\ heard /= << >>
    /\ heard' = Tail(heard)
    /\ LET said == Head(heard)
           madeSince(k) == k.is = "made" /\ (k.at >= said.since \/ ~DropMadeBeforeWatch)
           found(v) == v \in said.listing.views /\ v \in store /\ ~Making(v)
           stays(v) ==
               \/ known[v] = Unknown
               \/ madeSince(known[v]) /\ ~Missed(said.listing, known[v].mux, known[v].at, v)
           ended == { v \in Views : ~found(v) /\ ~stays(v) }
           listed == [v \in Views |->
               IF found(v) THEN Seen(said.listing.mux) ELSE IF v \in ended THEN Unknown ELSE known[v]]
           keptSince == [v \in Views |->
               IF KeepMadeOnEnd /\ madeSince(known[v]) THEN known[v] ELSE Unknown]
       IN
        /\ last' = said.listing
        /\ CASE said.says = "listed" -> /\ known' = listed
                                        /\ store' = store \ ended
             [] said.says = "emptied" -> /\ known' = keptSince
                                         /\ store' = store \ ended
             [] said.says = "went" -> /\ known' = keptSince
                                      /\ UNCHANGED store
    /\ UNCHANGED <<clock, mux, live, placedAt, pending, unopened, owns, woken, call, answer, reaping>>

-----------------------------------------------------------------------------

Next ==
    \/ \E v \in Views : Mux1LosesTerminal(v)
    \/ Mux1Crashes
    \/ OwnsHearsListing
    \/ OwnsHearsEnd
    \/ OwnsWakes
    \/ \E v \in Views : LayoutsOpens(v)
    \/ \E v \in Views : LayoutsRestores(v)
    \/ MuxMakes
    \/ MuxTimesOut
    \/ \E v \in pending : MuxFinishesTimedOutSpawn(v)
    \/ LayoutsHearsMade
    \/ LayoutsHearsUnmade
    \/ LayoutsDropsViewBeingMade
    \/ MuxReaps
    \/ LayoutsHearsOwns

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------

LiveMadeNotWiped ==
    \A v \in live \cap store : known[v].mux = mux.runs \/ Unheard(v)

NoOrphanedMuxTerminal ==
    \A v \in live : v \in store \/ Unheard(v) \/ reaping = v

NoMissedOwnsWake ==
    (owns.watches = 0 /\ \E v \in live : known[v].mux = 2) => woken

OwnsIsCaughtUp ==
    owns.watches /= 0 /\ owns.watches = mux.runs /\ owns.told = ListingNow /\ heard = << >>

NoDeadTerminalStaysKnown ==
    OwnsIsCaughtUp => \A v \in Views : known[v] = Unknown \/ v \in live

=============================================================================
