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

Started == 1..MaxGeneration
Flows ==
    [phase : {"none"}, mode : {"unattended"}, view : {0}, generation : Generations]
    \cup [phase : {"running"}, mode : {"unattended"}, view : 0..MaxViews, generation : Started]
    \cup [phase : {"stopping"}, mode : {"unattended"}, view : ViewIds, generation : Started]
    \cup [phase : {"opening"}, mode : {"interactive"}, view : {0}, generation : Started]
    \cup [phase : {"waiting", "paused_waiting"}, mode : {"interactive"}, view : ViewIds,
          generation : Started]
    \cup [phase : {"paused"}, mode : Modes, view : 0..MaxViews, generation : Started]
Messages ==
    [says : {"known"}, revision : Revisions, holds : BOOLEAN]
    \cup [says : {"start"}, revision : 1..MaxRevision, mode : Modes]
Openers ==
    [generation : Started, kind : Modes, state : {"spawned", "failed"}, view : {0},
     replaces : 0..MaxViews]
    \cup [generation : Started, kind : Modes, state : {"opened"}, view : ViewIds,
          replaces : 0..MaxViews]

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
    /\ layouts = [revision |-> 0, worktree |-> "unborn"]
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
    /\ layouts \in [revision : Revisions, worktree : {"unborn", "held", "gone"}]
    /\ coreQueue \in Seq([revision : Revisions, holds : BOOLEAN])
    /\ Len(coreQueue) <= MaxRevision
    /\ core \in [revision : Revisions, holds : BOOLEAN, told : BOOLEAN]
    /\ flowsQueue \in Seq(Messages)
    /\ Len(flowsQueue) <= 2
    /\ asking \in {NoStart} \cup [mode : Modes, revision : 1..MaxRevision]
    /\ starts \in 0..MaxStarts
    /\ known \in {NoSnapshot} \cup [heard : {TRUE}, revision : Revisions, held : BOOLEAN]
    /\ seen \in Revisions
    /\ IgnoreStaleWorktrees /\ seen /= 0 /\ known.heard => known.revision < seen
    /\ flow \in Flows
    /\ flow.view /= 0 => views[flow.view] /= "unused"
    /\ nextGeneration \in (flow.generation + 1)..(MaxGeneration + 1)
    /\ startedAt \in Revisions
    /\ flow.phase /= "none" => startedAt /= 0
    /\ views \in [ViewIds -> {"unused", "step", "interactive", "exited", "user", "closed"}]
    /\ openWorkers \subseteq Openers
    /\ \A w \in openWorkers : w.generation < nextGeneration
    /\ takeOverWorkers \subseteq
        [generation : Started, stops : ViewIds, state : {"waiting", "ended", "gave_up"}]
    /\ openedStale \in BOOLEAN

-----------------------------------------------------------------------------

LayoutsHold == layouts.worktree = "held"

LayoutsChange(worktree) ==
    /\ layouts.revision < MaxRevision
    /\ LET revision == layouts.revision + 1 IN
        /\ layouts' = [revision |-> revision, worktree |-> worktree]
        /\ coreQueue' = Append(coreQueue, [revision |-> revision, holds |-> worktree = "held"])
    /\ UNCHANGED <<core, flowsQueue, asking, starts, known, seen, flow, nextGeneration, startedAt,
                   openWorkers, takeOverWorkers, openedStale>>

LayoutsAddsWorktree ==
    /\ layouts.worktree = "unborn"
    /\ LayoutsChange("held")
    /\ UNCHANGED views

LayoutsDropsWorktree ==
    /\ LayoutsHold
    /\ LayoutsChange("gone")
    /\ views' = [v \in ViewIds |-> IF views[v] = "unused" THEN "unused" ELSE "closed"]

LayoutsChangesElsewhere ==
    /\ LayoutsChange(layouts.worktree)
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
        [says |-> "known", revision |-> core.revision, holds |-> core.holds])
    /\ UNCHANGED <<layouts, coreQueue, asking, starts, known, seen, flow, nextGeneration, startedAt, viewVars>>

DaemonReadsFolder(mode) ==
    /\ LayoutsHold
    /\ asking = NoStart
    /\ starts < MaxStarts
    /\ asking' = [mode |-> mode, revision |-> layouts.revision]
    /\ starts' = starts + 1
    /\ UNCHANGED <<layouts, coreQueue, core, flowsQueue, known, seen, flow, nextGeneration, startedAt, viewVars>>

DaemonSendsStart ==
    /\ asking /= NoStart
    /\ Len(flowsQueue) < 2
    /\ flowsQueue' = Append(flowsQueue,
        [says |-> "start", revision |-> asking.revision, mode |-> asking.mode])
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
    /\ LayoutsHold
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
       \/ /\ LayoutsHold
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
             /\ IF LayoutsHold /\ UnusedViews /= {}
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
    (startedAt /= 0 /\ LayoutsHold) => flow.phase /= "none"

NoFlowOutlivesItsWorktree ==
    (/\ ~LayoutsHold
     /\ coreQueue = << >>
     /\ core.told
     /\ \A i \in 1..Len(flowsQueue) : flowsQueue[i].says /= "known")
        => flow.phase = "none"

=============================================================================
