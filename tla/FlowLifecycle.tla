--------------------------- MODULE FlowLifecycle ---------------------------
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    MaxViews,
    MaxRevision,
    MaxStarts,
    MaxGeneration,
    IgnoreStaleWorktrees,
    RefuseGoneWorktree,
    GuardInFlightOpen,
    BindTakeOverToGeneration,
    CloseAbandonedInteractive

VARIABLES
    layouts,
    coreQueue,
    core,
    flowsQueue,
    asking,
    starts,
    known,
    seen,
    flow,
    nextGeneration,
    startedAt,
    views,
    openWorkers,
    takeOverWorkers,
    openedStale

worktreeVars == <<layouts, coreQueue, core, flowsQueue, asking, starts, known, seen>>
viewVars == <<views, openWorkers, takeOverWorkers, openedStale>>
vars == <<worktreeVars, flow, nextGeneration, startedAt, viewVars>>

ViewIds == 1..MaxViews
Revisions == 0..MaxRevision
Generations == 0..MaxGeneration
Modes == {"unattended", "interactive"}

NoFlow == [phase |-> "none", mode |-> "unattended", view |-> 0, generation |-> 0]
NoSnapshot == [heard |-> FALSE, revision |-> 0, held |-> FALSE]
NoStart == [mode |-> "none", revision |-> 0]

UnusedViews == { v \in ViewIds : views[v] = "unused" }
FreshView == CHOOSE v \in UnusedViews : \A u \in UnusedViews : v <= u
StepViews == { v \in ViewIds : views[v] \in {"step", "interactive", "exited"} }

OpensUnattended == \E w \in openWorkers : w.kind = "unattended"
HoldsControls == GuardInFlightOpen /\ OpensUnattended

Leaves(v) ==
    \E w \in openWorkers :
        \/ w.state = "spawned" /\ w.replaces = v
        \/ w.state = "opened" /\ w.view = v /\ w.generation /= flow.generation

RunningSteps == { v \in ViewIds : views[v] = "step" }
StayingAgents == { v \in ViewIds : views[v] \in {"step", "interactive"} /\ ~Leaves(v) }

ClosedIn(shown, v) == IF v /= 0 /\ shown[v] /= "user" THEN [shown EXCEPT ![v] = "closed"] ELSE shown

Init ==
    /\ layouts = [revision |-> 0, holds |-> FALSE, went |-> FALSE]
    /\ coreQueue = << >>
    /\ core = [revision |-> 0, holds |-> FALSE, told |-> FALSE]
    /\ flowsQueue = << >>
    /\ asking = NoStart
    /\ starts = 0
    /\ known = NoSnapshot
    /\ seen = 0
    /\ flow = NoFlow
    /\ nextGeneration = 1
    /\ startedAt = 0
    /\ views = [v \in ViewIds |-> "unused"]
    /\ openWorkers = {}
    /\ takeOverWorkers = {}
    /\ openedStale = FALSE

TypeOK ==
    /\ layouts \in [revision : Revisions, holds : BOOLEAN, went : BOOLEAN]
    /\ coreQueue \in Seq([revision : Revisions, holds : BOOLEAN])
    /\ Len(coreQueue) <= MaxRevision
    /\ core \in [revision : Revisions, holds : BOOLEAN, told : BOOLEAN]
    /\ flowsQueue \in Seq([says : {"known", "start"}, revision : Revisions, holds : BOOLEAN, mode : Modes])
    /\ Len(flowsQueue) <= 2
    /\ asking \in [mode : Modes \cup {"none"}, revision : Revisions]
    /\ starts \in 0..MaxStarts
    /\ known \in [heard : BOOLEAN, revision : Revisions, held : BOOLEAN]
    /\ seen \in Revisions
    /\ IgnoreStaleWorktrees /\ seen /= 0 /\ known.heard => known.revision < seen
    /\ flow.phase \in {"none", "running", "opening", "waiting", "paused", "paused_waiting", "stopping"}
    /\ flow.mode \in Modes
    /\ flow.view \in 0..MaxViews
    /\ flow.generation \in Generations
    /\ flow.phase \in {"none", "opening"} => flow.view = 0
    /\ flow.phase \in {"waiting", "paused_waiting", "stopping"} => flow.view /= 0
    /\ flow.view /= 0 => views[flow.view] \in {"step", "interactive", "exited", "user", "closed"}
    /\ nextGeneration \in 1..(MaxGeneration + 1)
    /\ startedAt \in Revisions
    /\ views \in [ViewIds -> {"unused", "step", "interactive", "exited", "user", "closed"}]
    /\ openWorkers \subseteq
        [generation : 1..MaxGeneration, kind : Modes, state : {"spawned", "opened", "failed"},
         view : 0..MaxViews, replaces : 0..MaxViews]
    /\ \A w \in openWorkers : (w.state = "opened") = (w.view /= 0)
    /\ takeOverWorkers \subseteq
        [generation : 1..MaxGeneration, stops : ViewIds, state : {"waiting", "ended", "gave_up"}]
    /\ openedStale \in BOOLEAN

-----------------------------------------------------------------------------

LayoutsChange(holds, went) ==
    /\ layouts.revision < MaxRevision
    /\ LET revision == layouts.revision + 1 IN
        /\ layouts' = [revision |-> revision, holds |-> holds, went |-> went]
        /\ coreQueue' = Append(coreQueue, [revision |-> revision, holds |-> holds])
    /\ UNCHANGED <<core, flowsQueue, asking, starts, known, seen, flow, nextGeneration, startedAt,
                   openWorkers, takeOverWorkers, openedStale>>

LayoutsAddsWorktree ==
    /\ ~layouts.holds
    /\ ~layouts.went
    /\ LayoutsChange(TRUE, FALSE)
    /\ UNCHANGED views

LayoutsDropsWorktree ==
    /\ layouts.holds
    /\ LayoutsChange(FALSE, TRUE)
    /\ views' = [v \in ViewIds |-> IF views[v] = "unused" THEN "unused" ELSE "closed"]

LayoutsChangesElsewhere ==
    /\ LayoutsChange(layouts.holds, layouts.went)
    /\ UNCHANGED views

CoreHearsProjects ==
    /\ Len(coreQueue) > 0
    /\ core' = [revision |-> Head(coreQueue).revision, holds |-> Head(coreQueue).holds, told |-> FALSE]
    /\ coreQueue' = Tail(coreQueue)
    /\ UNCHANGED <<layouts, flowsQueue, asking, starts, known, seen, flow, nextGeneration, startedAt, viewVars>>

CoreTellsFlows ==
    /\ ~core.told
    /\ Len(flowsQueue) < 2
    /\ core' = [core EXCEPT !.told = TRUE]
    /\ flowsQueue' = Append(flowsQueue,
        [says |-> "known", revision |-> core.revision, holds |-> core.holds, mode |-> "unattended"])
    /\ UNCHANGED <<layouts, coreQueue, asking, starts, known, seen, flow, nextGeneration, startedAt, viewVars>>

DaemonReadsFolder(mode) ==
    /\ layouts.holds
    /\ asking = NoStart
    /\ starts < MaxStarts
    /\ asking' = [mode |-> mode, revision |-> layouts.revision]
    /\ starts' = starts + 1
    /\ UNCHANGED <<layouts, coreQueue, core, flowsQueue, known, seen, flow, nextGeneration, startedAt, viewVars>>

DaemonSendsStart ==
    /\ asking /= NoStart
    /\ Len(flowsQueue) < 2
    /\ flowsQueue' = Append(flowsQueue,
        [says |-> "start", revision |-> asking.revision, holds |-> TRUE, mode |-> asking.mode])
    /\ asking' = NoStart
    /\ UNCHANGED <<layouts, coreQueue, core, starts, known, seen, flow, nextGeneration, startedAt, viewVars>>

-----------------------------------------------------------------------------

FlowsHearsWorktrees ==
    /\ Len(flowsQueue) > 0
    /\ Head(flowsQueue).says = "known"
    /\ flowsQueue' = Tail(flowsQueue)
    /\ LET told == Head(flowsQueue)
           older == IgnoreStaleWorktrees /\ known.heard /\ told.revision < known.revision
           stillSeen == IgnoreStaleWorktrees /\ told.revision < seen
       IN
        IF older
        THEN UNCHANGED <<known, seen, flow>>
        ELSE /\ known' = [heard |-> TRUE, revision |-> told.revision, held |-> told.holds]
             /\ seen' = IF stillSeen THEN seen ELSE 0
             /\ flow' = IF told.holds \/ stillSeen THEN flow ELSE NoFlow
    /\ UNCHANGED <<layouts, coreQueue, core, asking, starts, nextGeneration, startedAt, viewVars>>

FlowsHearsStart ==
    /\ Len(flowsQueue) > 0
    /\ Head(flowsQueue).says = "start"
    /\ flowsQueue' = Tail(flowsQueue)
    /\ LET start == Head(flowsQueue)
           newer == ~known.heard \/ known.revision < start.revision
           nowSeen == IF newer /\ seen < start.revision THEN start.revision ELSE seen
           gone == RefuseGoneWorktree /\ nowSeen = 0 /\ ~known.held
       IN
        /\ seen' = nowSeen
        /\ IF gone \/ flow.phase /= "none" \/ HoldsControls \/ nextGeneration > MaxGeneration
           THEN UNCHANGED <<flow, nextGeneration, startedAt, openWorkers>>
           ELSE /\ flow' = [phase |-> IF start.mode = "unattended" THEN "running" ELSE "opening",
                            mode |-> start.mode, view |-> 0, generation |-> nextGeneration]
                /\ nextGeneration' = nextGeneration + 1
                /\ startedAt' = start.revision
                /\ openWorkers' = openWorkers \cup
                    {[generation |-> nextGeneration, kind |-> start.mode, state |-> "spawned",
                      view |-> 0, replaces |-> 0]}
    /\ UNCHANGED <<layouts, coreQueue, core, asking, starts, known, views, takeOverWorkers, openedStale>>

-----------------------------------------------------------------------------

WorkerOpensTerminal(w) ==
    /\ w \in openWorkers
    /\ w.state = "spawned"
    /\ layouts.holds
    /\ UnusedViews /= {}
    /\ views' = [ClosedIn(views, w.replaces) EXCEPT
        ![FreshView] = IF w.kind = "unattended" THEN "step" ELSE "interactive"]
    /\ openWorkers' = (openWorkers \ {w}) \cup {[w EXCEPT !.state = "opened", !.view = FreshView]}
    /\ UNCHANGED <<worktreeVars, flow, nextGeneration, startedAt, takeOverWorkers, openedStale>>

WorkerFailsToOpen(w) ==
    /\ w \in openWorkers
    /\ w.state = "spawned"
    /\ views' = ClosedIn(views, w.replaces)
    /\ openWorkers' = (openWorkers \ {w}) \cup {[w EXCEPT !.state = "failed"]}
    /\ UNCHANGED <<worktreeVars, flow, nextGeneration, startedAt, takeOverWorkers, openedStale>>

FlowsHearsOpened(w) ==
    /\ w \in openWorkers
    /\ w.state = "opened"
    /\ openWorkers' = openWorkers \ {w}
    /\ IF w.generation = flow.generation
       THEN /\ flow' = [flow EXCEPT !.view = w.view, !.phase = IF @ = "opening" THEN "waiting" ELSE @]
            /\ UNCHANGED views
       ELSE IF w.kind = "interactive" /\ ~CloseAbandonedInteractive
       THEN UNCHANGED <<flow, views>>
       ELSE IF flow.phase = "paused" /\ flow.view = 0
       THEN /\ flow' = [flow EXCEPT !.view = w.view]
            /\ UNCHANGED views
       ELSE /\ views' = ClosedIn(views, w.view)
            /\ UNCHANGED flow
    /\ UNCHANGED <<worktreeVars, nextGeneration, startedAt, takeOverWorkers, openedStale>>

FlowsHearsUnopened(w) ==
    /\ w \in openWorkers
    /\ w.state = "failed"
    /\ openWorkers' = openWorkers \ {w}
    /\ flow' = IF w.generation = flow.generation THEN [flow EXCEPT !.phase = "paused"] ELSE flow
    /\ UNCHANGED <<worktreeVars, nextGeneration, startedAt, views, takeOverWorkers, openedStale>>

StepExits(v) ==
    /\ views[v] = "step"
    /\ views' = [views EXCEPT ![v] = "exited"]
    /\ UNCHANGED <<worktreeVars, flow, nextGeneration, startedAt, openWorkers, takeOverWorkers, openedStale>>

-----------------------------------------------------------------------------

StepRuns == flow.view /= 0 /\ views[flow.view] = "step"
MovesOn == nextGeneration <= MaxGeneration /\ nextGeneration' = nextGeneration + 1

ControlPause ==
    /\ flow.phase \in {"running", "opening", "waiting"}
    /\ MovesOn
    /\ flow' = [flow EXCEPT !.phase = IF @ = "waiting" THEN "paused_waiting" ELSE "paused",
                            !.generation = nextGeneration]
    /\ UNCHANGED <<worktreeVars, startedAt, viewVars>>

ControlReopen ==
    /\ flow.phase \in {"paused", "waiting", "paused_waiting"}
    /\ ~HoldsControls
    /\ ~StepRuns
    /\ MovesOn
    /\ flow' = [flow EXCEPT !.phase = IF flow.mode = "unattended" THEN "running" ELSE "opening",
                            !.view = 0, !.generation = nextGeneration]
    /\ openWorkers' = openWorkers \cup
        {[generation |-> nextGeneration, kind |-> flow.mode, state |-> "spawned", view |-> 0,
          replaces |-> flow.view]}
    /\ UNCHANGED <<worktreeVars, startedAt, views, takeOverWorkers, openedStale>>

ControlResumeWaiting ==
    /\ flow.phase = "paused_waiting"
    /\ ~HoldsControls
    /\ MovesOn
    /\ flow' = [flow EXCEPT !.phase = "waiting", !.generation = nextGeneration]
    /\ views' = IF views[flow.view] = "user" THEN [views EXCEPT ![flow.view] = "interactive"] ELSE views
    /\ UNCHANGED <<worktreeVars, startedAt, openWorkers, takeOverWorkers, openedStale>>

ControlTakeOverRunning ==
    /\ flow.phase = "running"
    /\ flow.view /= 0
    /\ ~HoldsControls
    /\ MovesOn
    /\ flow' = [flow EXCEPT !.phase = "stopping", !.generation = nextGeneration]
    /\ takeOverWorkers' = takeOverWorkers \cup
        {[generation |-> nextGeneration, stops |-> flow.view, state |-> "waiting"]}
    /\ UNCHANGED <<worktreeVars, startedAt, views, openWorkers, openedStale>>

ControlTakeOverPaused ==
    /\ flow.phase \in {"paused", "paused_waiting"}
    /\ ~HoldsControls
    /\ ~StepRuns
    /\ MovesOn
    /\ flow' = [flow EXCEPT !.generation = nextGeneration]
    /\ \/ /\ flow.view /= 0
          /\ views[flow.view] /= "closed"
          /\ views' = [views EXCEPT ![flow.view] = "user"]
       \/ /\ layouts.holds
          /\ UnusedViews /= {}
          /\ views' = [views EXCEPT ![FreshView] = "user"]
    /\ UNCHANGED <<worktreeVars, startedAt, openWorkers, takeOverWorkers, openedStale>>

ControlAbort ==
    /\ flow.phase /= "none"
    /\ MovesOn
    /\ flow' = [NoFlow EXCEPT !.generation = nextGeneration]
    /\ views' = ClosedIn(views, flow.view)
    /\ startedAt' = 0
    /\ UNCHANGED <<worktreeVars, openWorkers, takeOverWorkers, openedStale>>

-----------------------------------------------------------------------------

TakeOverWorkerHearsEnd(t) ==
    /\ t \in takeOverWorkers
    /\ t.state = "waiting"
    /\ views[t.stops] /= "step"
    /\ takeOverWorkers' = (takeOverWorkers \ {t}) \cup {[t EXCEPT !.state = "ended"]}
    /\ UNCHANGED <<worktreeVars, flow, nextGeneration, startedAt, views, openWorkers, openedStale>>

TakeOverWorkerGivesUp(t) ==
    /\ t \in takeOverWorkers
    /\ t.state = "waiting"
    /\ takeOverWorkers' = (takeOverWorkers \ {t}) \cup {[t EXCEPT !.state = "gave_up"]}
    /\ UNCHANGED <<worktreeVars, flow, nextGeneration, startedAt, views, openWorkers, openedStale>>

FlowsHearsStepEnded(t) ==
    /\ t \in takeOverWorkers
    /\ t.state = "ended"
    /\ takeOverWorkers' = takeOverWorkers \ {t}
    /\ LET stale == t.generation /= flow.generation IN
        IF stale /\ BindTakeOverToGeneration
        THEN UNCHANGED <<flow, views, openedStale>>
        ELSE /\ flow' = IF flow.phase = "stopping" THEN [flow EXCEPT !.phase = "paused"] ELSE flow
             /\ IF layouts.holds /\ UnusedViews /= {}
                THEN /\ views' = [views EXCEPT ![FreshView] = "user"]
                     /\ openedStale' = (openedStale \/ stale)
                ELSE UNCHANGED <<views, openedStale>>
    /\ UNCHANGED <<worktreeVars, nextGeneration, startedAt, openWorkers>>

FlowsHearsTakeOverFailed(t) ==
    /\ t \in takeOverWorkers
    /\ t.state = "gave_up"
    /\ takeOverWorkers' = takeOverWorkers \ {t}
    /\ flow' = IF t.generation = flow.generation /\ flow.phase = "stopping"
               THEN [flow EXCEPT !.phase = "paused"]
               ELSE flow
    /\ UNCHANGED <<worktreeVars, nextGeneration, startedAt, views, openWorkers, openedStale>>

-----------------------------------------------------------------------------

Next ==
    \/ LayoutsAddsWorktree
    \/ LayoutsDropsWorktree
    \/ LayoutsChangesElsewhere
    \/ CoreHearsProjects
    \/ CoreTellsFlows
    \/ \E mode \in Modes : DaemonReadsFolder(mode)
    \/ DaemonSendsStart
    \/ FlowsHearsWorktrees
    \/ FlowsHearsStart
    \/ \E w \in openWorkers : WorkerOpensTerminal(w)
    \/ \E w \in openWorkers : WorkerFailsToOpen(w)
    \/ \E w \in openWorkers : FlowsHearsOpened(w)
    \/ \E w \in openWorkers : FlowsHearsUnopened(w)
    \/ \E v \in ViewIds : StepExits(v)
    \/ ControlPause
    \/ ControlReopen
    \/ ControlResumeWaiting
    \/ ControlTakeOverRunning
    \/ ControlTakeOverPaused
    \/ ControlAbort
    \/ \E t \in takeOverWorkers : TakeOverWorkerHearsEnd(t)
    \/ \E t \in takeOverWorkers : TakeOverWorkerGivesUp(t)
    \/ \E t \in takeOverWorkers : FlowsHearsStepEnded(t)
    \/ \E t \in takeOverWorkers : FlowsHearsTakeOverFailed(t)

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------

AtMostOneActiveAgent ==
    /\ Cardinality(RunningSteps) <= 1
    /\ Cardinality(StayingAgents) <= 1
    /\ ~openedStale

NoOrphanedStepView ==
    openWorkers = {} => StepViews \subseteq {flow.view}

StartedFlowSurvivesCoreSync ==
    (startedAt /= 0 /\ layouts.holds) => flow.phase /= "none"

NoFlowOutlivesItsWorktree ==
    (/\ ~layouts.holds
     /\ coreQueue = << >>
     /\ core.told
     /\ \A i \in 1..Len(flowsQueue) : flowsQueue[i].says /= "known")
        => flow.phase = "none"

=============================================================================
