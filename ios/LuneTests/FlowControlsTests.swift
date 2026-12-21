import Accessibility
import LunePhone
import Testing

@testable import Lune

@MainActor
struct FlowControlsTests {
    private func flow(
        state: FlowState,
        harness: Harness? = .claudeCode,
        harnessNext: Harness? = nil,
        detail: String? = nil,
        controls: [FlowControl] = [],
        overnight: Bool = false,
        pendingLandHold: String? = nil
    ) -> Flow {
        Flow(
            harness: harness,
            harnessNext: harnessNext,
            flowName: "pr",
            progress: "1/3",
            activeView: nil,
            since: nil,
            badge: "running",
            state: state,
            detail: detail,
            awaitingIdle: nil,
            limitResetsAt: nil,
            controls: controls,
            interactive: false,
            overnight: overnight,
            pendingLandHold: pendingLandHold)
    }

    private func pausedFlow(
        noticeDismissed: Bool,
        detail: String? = nil,
        awaitingIdle: String? = nil,
        controls: [FlowControl] = []
    ) -> Flow {
        Flow(
            harness: .claudeCode,
            harnessNext: nil,
            flowName: "pr",
            progress: "1/3",
            activeView: nil,
            since: nil,
            badge: "paused",
            state: .paused(noticeDismissed: noticeDismissed),
            detail: detail,
            awaitingIdle: awaitingIdle,
            limitResetsAt: nil,
            controls: controls,
            interactive: false,
            overnight: false,
            pendingLandHold: nil)
    }

    @Test func activeNonDoneFlowsAllowHarnessSwitchingWithoutPausedControls() {
        let activeStates: [FlowState] = [
            .queued, .running, .landing, .waitingInteractive, .held(noticeDismissed: false),
            .confirmMerge,
        ]
        for state in activeStates {
            let active = flow(state: state, controls: [.retryStep, .pause, .abort])
            #expect(active.harnessSwitchMode == .active)
            #expect(active.canSwitchHarness)
            #expect(active.hasMenuActions)
            #expect(active.switchHarnessControl == .resume)
            #expect(active.acceptsHarnessSwitch(control: .resume, harness: .codex))
            #expect(!active.acceptsHarnessSwitch(control: .retryStep, harness: .codex))
            #expect(
                active.busySpoken(control: .resume, harness: .codex, worktree: "feat")
                    == Spoken("Switching harness on feat…", .low))
            #expect(
                active.completedSpoken(control: .resume, harness: .codex, worktree: "feat")
                    == Spoken("Switched harness on feat to Codex"))
        }

        let doneStates: [FlowState] = [.merged, .readyToMerge, .reviewed]
        for state in doneStates {
            let done = flow(state: state, controls: [])
            #expect(done.harnessSwitchMode == nil)
            #expect(!done.canSwitchHarness)
            #expect(done.switchHarnessControl == nil)
            #expect(!done.hasMenuActions)
            #expect(!done.acceptsHarnessSwitch(control: .resume, harness: .codex))
        }
    }

    @Test func pausedAndWaitLimitFlowsRequirePausedControlToSwitchHarness() {
        let pausedStates: [FlowState] = [
            .paused(noticeDismissed: false),
            .waitingForGithub,
            .waitingForAgentQuota,
        ]
        for state in pausedStates {
            let both = flow(state: state, controls: [.resume, .retryStep, .abort])
            #expect(both.harnessSwitchMode == .paused(.resume))
            #expect(both.canSwitchHarness)
            #expect(both.switchHarnessControl == .resume)
            #expect(both.acceptsHarnessSwitch(control: .resume, harness: .codex))
            #expect(both.acceptsHarnessSwitch(control: .retryStep, harness: .codex))
            #expect(
                both.busySpoken(control: .resume, harness: .codex, worktree: "feat")
                    == Spoken("Resuming feat…", .low))
            #expect(
                both.completedSpoken(control: .resume, harness: .codex, worktree: "feat")
                    == Spoken("Resumed feat with Codex"))

            let retryOnly = flow(state: state, controls: [.retryStep, .abort])
            #expect(retryOnly.harnessSwitchMode == .paused(.retryStep))
            #expect(retryOnly.canSwitchHarness)
            #expect(retryOnly.switchHarnessControl == .retryStep)
            #expect(!retryOnly.acceptsHarnessSwitch(control: .resume, harness: .codex))
            #expect(retryOnly.acceptsHarnessSwitch(control: .retryStep, harness: .codex))

            let takenOver = flow(state: state, controls: [.advance, .abort])
            #expect(takenOver.harnessSwitchMode == nil)
            #expect(!takenOver.canSwitchHarness)
            #expect(takenOver.switchHarnessControl == nil)
            #expect(!takenOver.acceptsHarnessSwitch(control: .resume, harness: .codex))
        }
    }

    @Test func overnightFlowsRejectDisallowedHarnesses() {
        let overnight = flow(state: .running, harness: .claudeCode, overnight: true)
        #expect(overnight.acceptsHarnessSwitch(control: .resume, harness: .claudeCode))
        #expect(overnight.acceptsHarnessSwitch(control: .resume, harness: .antigravity))
        #expect(!overnight.acceptsHarnessSwitch(control: .resume, harness: .codex))
        #expect(!overnight.acceptsHarnessSwitch(control: .resume, harness: .pi))
    }

    @Test func harnessOptionsAnnotateCurrentPendingAndOvernightRestrictions() {
        let pending = flow(state: .running, harness: .claudeCode, harnessNext: .codex)
        #expect(
            pending.harnessOptions == [
                HarnessOption(
                    harness: .claudeCode, title: "Claude · current (clears next)", isEnabled: true),
                HarnessOption(harness: .antigravity, title: "agy", isEnabled: true),
                HarnessOption(harness: .codex, title: "Codex · next", isEnabled: true),
                HarnessOption(harness: .pi, title: "Pi", isEnabled: true),
            ])

        let overnight = flow(state: .running, harness: .claudeCode, overnight: true)
        #expect(
            overnight.harnessOptions == [
                HarnessOption(harness: .claudeCode, title: "Claude · current", isEnabled: true),
                HarnessOption(harness: .antigravity, title: "agy", isEnabled: true),
                HarnessOption(
                    harness: .codex, title: "Codex · unavailable overnight", isEnabled: false),
                HarnessOption(harness: .pi, title: "Pi · unavailable overnight", isEnabled: false),
            ])
    }

    @Test func harnessTitlesMatchSpokenWords() {
        let switching = flow(state: .running, harness: .claudeCode, harnessNext: .antigravity)
        #expect(switching.harnessWords?.shown == "Claude → agy")
        #expect(switching.harnessWords?.spoken == "Claude, switching to agy")
        #expect(Harness.claudeCode.title == "Claude")
        #expect(Harness.codex.title == "Codex")
        #expect(Harness.pi.title == "Pi")
        #expect(Harness.antigravity.title == "agy")
    }

    @Test func awaitingIdleStaysVisibleWhenPauseNoticeIsDismissed() {
        let settling = pausedFlow(
            noticeDismissed: true,
            detail: "user paused",
            awaitingIdle: "current step is still ending",
            controls: [.abort]
        )
        #expect(!settling.showsDetail)
        #expect(settling.awaitingIdleText == "Waiting: current step is still ending")
        #expect(
            settling.awaitingIdleMenuText
                == "Recovery unavailable: current step is still ending")
        #expect(settling.hasMenuActions)

        let waitingOnly = pausedFlow(
            noticeDismissed: true,
            awaitingIdle: "a step is still opening",
            controls: []
        )
        #expect(waitingOnly.awaitingIdleText == "Waiting: a step is still opening")
        #expect(
            waitingOnly.awaitingIdleMenuText
                == "Recovery unavailable: a step is still opening")
        #expect(waitingOnly.hasMenuActions)

        let settled = pausedFlow(
            noticeDismissed: true,
            awaitingIdle: nil,
            controls: []
        )
        #expect(settled.awaitingIdleText == nil)
        #expect(settled.awaitingIdleMenuText == nil)
        #expect(!settled.hasMenuActions)
    }

    @Test func advanceContextualizesOnlyForHeldFlowsAndExcludesSwipe() {
        let heldState = FlowState.held(noticeDismissed: false)
        #expect(FlowControl.advance.title(for: heldState) == "Release hold & land")
        #expect(FlowControl.advance.systemImage(for: heldState) == "hand.raised.slash")
        #expect(FlowControl.advance.title(for: .waitingInteractive) == "Advance")
        #expect(FlowControl.advance.systemImage(for: .waitingInteractive) == "forward.frame")
        #expect(FlowControl.advance.title(for: .confirmMerge) == "Advance")
        #expect(FlowControl.advance.systemImage(for: .confirmMerge) == "forward.frame")

        let heldFlow = flow(
            state: heldState,
            detail: "waiting for https://github.com/org/repo/pull/42 to merge",
            controls: [.advance, .dismissNotice, .abort]
        )
        #expect(heldFlow.swipeControls == [.dismissNotice])
        #expect(!heldFlow.swipeControls.contains(.advance))

        let interactiveFlow = flow(
            state: .waitingInteractive,
            controls: [.advance, .pause, .abort]
        )
        #expect(interactiveFlow.swipeControls.contains(.advance))

        let mergeFlow = flow(
            state: .confirmMerge,
            controls: [.advance, .abort]
        )
        #expect(mergeFlow.swipeControls.contains(.advance))
    }

    @Test func releasingHeldFlowRequiresConfirmationWithFullHoldDetail() {
        let fullReason =
            "wait for database migration window to finish and verify staging metrics before landing"
        let heldFlow = flow(
            state: .held(noticeDismissed: false),
            detail: fullReason,
            controls: [.advance, .dismissNotice, .abort]
        )
        let entry = FlowEntry(
            machine: "mac",
            project: ProjectTag(id: 1, name: "lune", colour: .blue),
            worktree: 7,
            worktreeName: "feat-hold",
            flow: heldFlow,
            terminal: nil
        )
        let target = FlowControlTarget(entry: entry)
        let coordinator = FlowControlCoordinator()
        let luned = Luned()
        let feedback = FlowControlFeedback(
            announcements: AnnouncementBus(),
            onSensory: { _ in },
            onFailure: { _ in }
        )

        coordinator.request(.advance, on: target, in: luned, feedback: feedback)

        #expect(coordinator.pendingReleaseHold == target)
        #expect(coordinator.pendingReleaseHold?.flow.releaseHoldConfirmationDetail == fullReason)
        #expect(!coordinator.isBusy(target.seat))

        coordinator.dismissReleaseHold()
        #expect(coordinator.pendingReleaseHold == nil)
    }

    @Test func pendingLandHoldShowsBeforeHeldPhaseAndEditabilityStopsAtLanding() {
        let runningHeld = flow(
            state: .running,
            pendingLandHold: "wait for deploy"
        )
        #expect(runningHeld.pendingLandHoldLine == "Hold before land: wait for deploy")
        #expect(runningHeld.canEditLandHold)
        #expect(runningHeld.hasLandHold)

        let queuedHeld = flow(
            state: .queued,
            pendingLandHold: "waiting for #42 to merge"
        )
        #expect(queuedHeld.pendingLandHoldLine == "Hold before land: waiting for #42 to merge")
        #expect(queuedHeld.canEditLandHold)

        let landing = flow(state: .landing)
        #expect(!landing.canEditLandHold)

        let merged = flow(state: .merged)
        #expect(!merged.canEditLandHold)
    }
}
