--------------------------- MODULE FlowLifecycle ---------------------------
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    MaxViews,
    IgnoreStaleWorktrees,
    GuardInFlightOpen,
    BindTakeOverToGeneration,
    CloseAbandonedInteractive

VARIABLES
    layoutsHasW,
    coreProjectsQueue,
    coreHasW,
    flowsWorktreeQueue,
    flowState,
    flowView,
    flowGen,
    flowStarted,
    flowAborted,
    nextViewId,
    views,
    openWorkers,
    takeoverWorkers

vars == <<
    layoutsHasW, coreProjectsQueue, coreHasW, flowsWorktreeQueue,
    flowState, flowView, flowGen, flowStarted, flowAborted,
    nextViewId, views, openWorkers, takeoverWorkers
>>

ViewIds == 1..MaxViews

OpenStepViews == { v \in ViewIds : views[v] \in {"running_step", "running_interactive", "exited"} }

ActiveStepViews == { v \in ViewIds : views[v] \in {"running_step", "running_interactive"} }

Init ==
    /\ layoutsHasW = FALSE
    /\ coreProjectsQueue = << >>
    /\ coreHasW = FALSE
    /\ flowsWorktreeQueue = << >>
    /\ flowState = "none"
    /\ flowView = 0
    /\ flowGen = 0
    /\ flowStarted = FALSE
    /\ flowAborted = FALSE
    /\ nextViewId = 1
    /\ views = [v \in ViewIds |-> "unused"]
    /\ openWorkers = {}
    /\ takeoverWorkers = {}

TypeOK ==
    /\ layoutsHasW \in BOOLEAN
    /\ coreProjectsQueue \in Seq(BOOLEAN)
    /\ Len(coreProjectsQueue) <= 2
    /\ coreHasW \in BOOLEAN
    /\ flowsWorktreeQueue \in Seq(BOOLEAN)
    /\ Len(flowsWorktreeQueue) <= 2
    /\ flowState \in {"none", "running_unattended", "running_interactive", "waiting_interactive", "paused"}
    /\ flowView \in 0..MaxViews
    /\ flowState = "none" => flowView = 0
    /\ flowGen \in 0..5
    /\ flowStarted \in BOOLEAN
    /\ flowAborted \in BOOLEAN
    /\ nextViewId \in 1..(MaxViews + 1)
    /\ views \in [ViewIds -> {"unused", "running_step", "running_interactive", "running_takeover", "exited", "closed"}]
    /\ openWorkers \subseteq [gen : 1..5, kind : {"unattended", "interactive"}, state : {"spawning", "opened"}, view : 0..MaxViews]
    /\ \A w \in openWorkers : (w.state = "spawning") = (w.view = 0)
    /\ takeoverWorkers \subseteq [gen : 1..5, stoppedView : 0..MaxViews, state : {"waiting", "ready", "done", "opened_stale"}]

-----------------------------------------------------------------------------

LayoutsCreateWorktree ==
    /\ ~layoutsHasW
    /\ Len(coreProjectsQueue) < 2
    /\ layoutsHasW' = TRUE
    /\ coreProjectsQueue' = Append(coreProjectsQueue, TRUE)
    /\ UNCHANGED <<coreHasW, flowsWorktreeQueue, flowState, flowView, flowGen, flowStarted, flowAborted,
                   nextViewId, views, openWorkers, takeoverWorkers>>

CoreNotifyWorktrees ==
    /\ Len(flowsWorktreeQueue) < 2
    /\ flowsWorktreeQueue' = Append(flowsWorktreeQueue, coreHasW)
    /\ UNCHANGED <<layoutsHasW, coreProjectsQueue, coreHasW, flowState, flowView, flowGen, flowStarted, flowAborted,
                   nextViewId, views, openWorkers, takeoverWorkers>>

CoreProcessProjects ==
    /\ Len(coreProjectsQueue) > 0
    /\ Len(flowsWorktreeQueue) < 2
    /\ LET hasW == Head(coreProjectsQueue) IN
        /\ coreHasW' = hasW
        /\ coreProjectsQueue' = Tail(coreProjectsQueue)
        /\ flowsWorktreeQueue' = Append(flowsWorktreeQueue, hasW)
    /\ UNCHANGED <<layoutsHasW, flowState, flowView, flowGen, flowStarted, flowAborted,
                   nextViewId, views, openWorkers, takeoverWorkers>>

FlowsHandleWorktreesKnown ==
    /\ Len(flowsWorktreeQueue) > 0
    /\ LET hasW == Head(flowsWorktreeQueue) IN
        /\ flowsWorktreeQueue' = Tail(flowsWorktreeQueue)
        /\ IF ~IgnoreStaleWorktrees /\ ~hasW /\ flowState /= "none"
           THEN /\ flowState' = "none"
                /\ flowView' = 0
                /\ flowGen' = 0
           ELSE UNCHANGED <<flowState, flowView, flowGen>>
    /\ UNCHANGED <<layoutsHasW, coreProjectsQueue, coreHasW, flowStarted, flowAborted,
                   nextViewId, views, openWorkers, takeoverWorkers>>

-----------------------------------------------------------------------------

StartFlowUnattended ==
    /\ layoutsHasW
    /\ flowState = "none"
    /\ ~flowStarted
    /\ flowGen < 5
    /\ flowState' = "running_unattended"
    /\ flowView' = 0
    /\ flowGen' = flowGen + 1
    /\ flowStarted' = TRUE
    /\ flowAborted' = FALSE
    /\ openWorkers' = openWorkers \cup {[gen |-> flowGen + 1, kind |-> "unattended", state |-> "spawning", view |-> 0]}
    /\ UNCHANGED <<layoutsHasW, coreProjectsQueue, coreHasW, flowsWorktreeQueue,
                   nextViewId, views, takeoverWorkers>>

StartFlowInteractive ==
    /\ layoutsHasW
    /\ flowState = "none"
    /\ ~flowStarted
    /\ flowGen < 5
    /\ flowState' = "running_interactive"
    /\ flowView' = 0
    /\ flowGen' = flowGen + 1
    /\ flowStarted' = TRUE
    /\ flowAborted' = FALSE
    /\ openWorkers' = openWorkers \cup {[gen |-> flowGen + 1, kind |-> "interactive", state |-> "spawning", view |-> 0]}
    /\ UNCHANGED <<layoutsHasW, coreProjectsQueue, coreHasW, flowsWorktreeQueue,
                   nextViewId, views, takeoverWorkers>>

-----------------------------------------------------------------------------

WorkerOpenNamedTerminal(w) ==
    /\ w \in openWorkers
    /\ w.state = "spawning"
    /\ nextViewId <= MaxViews
    /\ LET v == nextViewId
           vState == IF w.kind = "unattended" THEN "running_step" ELSE "running_interactive"
       IN
        /\ nextViewId' = nextViewId + 1
        /\ views' = [views EXCEPT ![v] = vState]
        /\ openWorkers' = (openWorkers \ {w}) \cup {[w EXCEPT !.state = "opened", !.view = v]}
    /\ UNCHANGED <<layoutsHasW, coreProjectsQueue, coreHasW, flowsWorktreeQueue,
                   flowState, flowView, flowGen, flowStarted, flowAborted, takeoverWorkers>>

FlowsHandleOpenWorkerDone(w) ==
    /\ w \in openWorkers
    /\ w.state = "opened"
    /\ openWorkers' = openWorkers \ {w}
    /\ IF w.gen /= flowGen
       THEN /\ UNCHANGED flowState
            /\ IF w.kind = "unattended" \/ CloseAbandonedInteractive
               THEN IF flowState = "paused" /\ flowView = 0
                    THEN /\ flowView' = w.view
                         /\ UNCHANGED views
                    ELSE /\ views' = [views EXCEPT ![w.view] = "closed"]
                         /\ UNCHANGED flowView
               ELSE UNCHANGED <<flowView, views>>
       ELSE IF flowState = "running_unattended" /\ flowView = 0
            THEN /\ flowView' = w.view
                 /\ UNCHANGED <<flowState, views>>
            ELSE IF flowState = "running_interactive" /\ flowView = 0
            THEN /\ flowState' = "waiting_interactive"
                 /\ flowView' = w.view
                 /\ UNCHANGED views
            ELSE UNCHANGED <<flowState, flowView, views>>
    /\ UNCHANGED <<layoutsHasW, coreProjectsQueue, coreHasW, flowsWorktreeQueue,
                   flowGen, flowStarted, flowAborted, nextViewId, takeoverWorkers>>

StepViewExits(v) ==
    /\ v \in ViewIds
    /\ views[v] = "running_step"
    /\ views' = [views EXCEPT ![v] = "exited"]
    /\ UNCHANGED <<layoutsHasW, coreProjectsQueue, coreHasW, flowsWorktreeQueue,
                   flowState, flowView, flowGen, flowStarted, flowAborted,
                   nextViewId, openWorkers, takeoverWorkers>>

-----------------------------------------------------------------------------

ControlPause ==
    /\ flowState \in {"running_unattended", "running_interactive"}
    /\ flowGen < 5
    /\ flowState' = "paused"
    /\ flowGen' = flowGen + 1
    /\ UNCHANGED <<layoutsHasW, coreProjectsQueue, coreHasW, flowsWorktreeQueue,
                   flowView, flowStarted, flowAborted, nextViewId, views, openWorkers, takeoverWorkers>>

ControlResume ==
    /\ flowState = "paused"
    /\ flowGen < 5
    /\ IF flowView = 0 THEN TRUE ELSE views[flowView] /= "running_step"
    /\ GuardInFlightOpen => openWorkers = {}
    /\ flowState' = "running_unattended"
    /\ flowView' = 0
    /\ flowGen' = flowGen + 1
    /\ openWorkers' = openWorkers \cup {[gen |-> flowGen + 1, kind |-> "unattended", state |-> "spawning", view |-> 0]}
    /\ views' = IF flowView /= 0 THEN [views EXCEPT ![flowView] = "closed"] ELSE views
    /\ UNCHANGED <<layoutsHasW, coreProjectsQueue, coreHasW, flowsWorktreeQueue,
                   flowStarted, flowAborted, nextViewId, takeoverWorkers>>

ControlTakeOver ==
    /\ flowState = "running_unattended"
    /\ flowGen < 5
    /\ Cardinality(takeoverWorkers) < 2
    /\ GuardInFlightOpen => openWorkers = {}
    /\ flowState' = "paused"
    /\ flowGen' = flowGen + 1
    /\ takeoverWorkers' = takeoverWorkers \cup {[gen |-> flowGen + 1, stoppedView |-> flowView, state |-> "waiting"]}
    /\ UNCHANGED <<layoutsHasW, coreProjectsQueue, coreHasW, flowsWorktreeQueue,
                   flowView, flowStarted, flowAborted, nextViewId, views, openWorkers>>

TakeOverWorkerReady(tw) ==
    /\ tw \in takeoverWorkers
    /\ tw.state = "waiting"
    /\ IF tw.stoppedView = 0 THEN TRUE ELSE views[tw.stoppedView] /= "running_step"
    /\ takeoverWorkers' = (takeoverWorkers \ {tw}) \cup {[tw EXCEPT !.state = "ready"]}
    /\ UNCHANGED <<layoutsHasW, coreProjectsQueue, coreHasW, flowsWorktreeQueue,
                   flowState, flowView, flowGen, flowStarted, flowAborted,
                   nextViewId, views, openWorkers>>

TakeOverWorkerOpen(tw) ==
    /\ tw \in takeoverWorkers
    /\ tw.state = "ready"
    /\ nextViewId <= MaxViews
    /\ IF BindTakeOverToGeneration /\ tw.gen /= flowGen
       THEN /\ takeoverWorkers' = (takeoverWorkers \ {tw}) \cup {[tw EXCEPT !.state = "done"]}
            /\ UNCHANGED <<nextViewId, views>>
       ELSE LET v == nextViewId
                nextState == IF tw.gen /= flowGen THEN "opened_stale" ELSE "done"
            IN
            /\ nextViewId' = nextViewId + 1
            /\ views' = [views EXCEPT ![v] = "running_takeover"]
            /\ takeoverWorkers' = (takeoverWorkers \ {tw}) \cup {[tw EXCEPT !.state = nextState]}
    /\ UNCHANGED <<layoutsHasW, coreProjectsQueue, coreHasW, flowsWorktreeQueue,
                   flowState, flowView, flowGen, flowStarted, flowAborted, openWorkers>>

ControlAbort ==
    /\ flowState /= "none"
    /\ flowGen < 5
    /\ flowState' = "none"
    /\ flowView' = 0
    /\ flowGen' = flowGen + 1
    /\ flowAborted' = TRUE
    /\ views' = IF flowView /= 0 THEN [views EXCEPT ![flowView] = "closed"] ELSE views
    /\ UNCHANGED <<layoutsHasW, coreProjectsQueue, coreHasW, flowsWorktreeQueue,
                   flowStarted, nextViewId, openWorkers, takeoverWorkers>>

-----------------------------------------------------------------------------

Next ==
    \/ LayoutsCreateWorktree
    \/ CoreNotifyWorktrees
    \/ CoreProcessProjects
    \/ FlowsHandleWorktreesKnown
    \/ StartFlowUnattended
    \/ StartFlowInteractive
    \/ \E w \in openWorkers : WorkerOpenNamedTerminal(w)
    \/ \E w \in openWorkers : FlowsHandleOpenWorkerDone(w)
    \/ \E v \in ViewIds : StepViewExits(v)
    \/ ControlPause
    \/ ControlResume
    \/ ControlTakeOver
    \/ \E tw \in takeoverWorkers : TakeOverWorkerReady(tw)
    \/ \E tw \in takeoverWorkers : TakeOverWorkerOpen(tw)
    \/ ControlAbort

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------

AtMostOneActiveAgent ==
    /\ Cardinality(ActiveStepViews) <= 1
    /\ ~(\E tw \in takeoverWorkers : tw.state = "opened_stale")

NoOrphanedViewAfterAbort ==
    (flowAborted /\ openWorkers = {} /\ \A tw \in takeoverWorkers : tw.state \in {"done", "opened_stale"})
        => OpenStepViews = {}

StartedFlowSurvivesCoreSync ==
    (flowStarted /\ ~flowAborted /\ layoutsHasW) => flowState /= "none"

=============================================================================
