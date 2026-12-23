import LunePhone
import Testing

@testable import Lune

@MainActor
struct FlowHoldTests {
    private func flow(
        state: FlowState,
        detail: String? = nil,
        controls: [FlowControl] = [],
        pendingLandHold: String? = nil,
        landHoldEditable: Bool = false
    ) -> Flow {
        Flow(
            harness: .claudeCode,
            harnessNext: nil,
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
            overnight: false,
            pendingLandHold: pendingLandHold,
            landHoldEditable: landHoldEditable)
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

    @Test func releasingHeldFlowRequiresConfirmationWithFullHoldDetail() async throws {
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
        let feedback = FlowControlFeedback(
            announcements: AnnouncementBus(),
            onSensory: { _ in },
            onFailure: { _ in }
        )

        try await withLuned(
            watching: "mac", machines: [emptyMachine("mac", reached: .reached)], flows: [entry]
        ) { luned in
            let coordinator = FlowControlCoordinator()
            coordinator.request(.advance, on: target, in: luned, feedback: feedback)

            #expect(coordinator.pendingReleaseHold == target)
            #expect(
                coordinator.pendingReleaseHold?.flow.releaseHoldConfirmationDetail == fullReason)
            #expect(!coordinator.isBusy(target.seat))

            coordinator.dismissReleaseHold()
            #expect(coordinator.pendingReleaseHold == nil)
        }
    }

    @Test func pendingLandHoldShowsBeforeHeldPhaseAndEditingSaysWhatItReplaces() {
        let runningHeld = flow(
            state: .running,
            pendingLandHold: "wait for deploy"
        )
        #expect(runningHeld.pendingLandHoldLine == "Hold before land: wait for deploy")
        #expect(
            runningHeld.holdEditMessage(worktree: "feat")
                == "Pause feat before landing until released. "
                + "This replaces the current hold: wait for deploy")
        #expect(runningHeld.hasLandHold)

        let queuedHeld = flow(
            state: .queued,
            pendingLandHold: "waiting for #42 to merge"
        )
        #expect(queuedHeld.pendingLandHoldLine == "Hold before land: waiting for #42 to merge")

        let paused = flow(
            state: .paused(noticeDismissed: false), detail: "you paused it at review",
            landHoldEditable: true)
        #expect(paused.hasMenuActions)
        #expect(
            paused.holdEditMessage(worktree: "feat")
                == "Pause feat before landing until released.")
    }

    @Test func confirmReleaseHoldReportsStaleFlowFailureWithNeutralUpdateTitle() async throws {
        #expect(FlowControlFeedback.updateFailureTitle == "Couldn’t update flow")

        let heldFlow = flow(
            state: .held(noticeDismissed: false),
            detail: "wait for release window",
            controls: [.advance, .abort]
        )
        let entry = FlowEntry(
            machine: "mac",
            project: ProjectTag(id: 1, name: "lune", colour: .blue),
            worktree: 9,
            worktreeName: "feat-stale-hold",
            flow: heldFlow,
            terminal: nil
        )
        let target = FlowControlTarget(entry: entry)
        var failure: ActionFailure?
        let feedback = FlowControlFeedback(
            announcements: AnnouncementBus(),
            onSensory: { _ in },
            onFailure: {
                failure = ActionFailure(FlowControlFeedback.updateFailureTitle, detail: $0)
            }
        )

        try await withLuned(
            watching: "mac", machines: [emptyMachine("mac", reached: .reached)], flows: []
        ) { luned in
            let coordinator = FlowControlCoordinator()

            coordinator.request(.advance, on: target, in: luned, feedback: feedback)
            #expect(coordinator.pendingReleaseHold == target)

            coordinator.confirmReleaseHold(of: target, in: luned, feedback: feedback)
            #expect(coordinator.pendingReleaseHold == nil)

            for _ in 0..<200 where failure == nil || coordinator.isBusy(target.seat) {
                try? await Task.sleep(for: .milliseconds(5))
            }

            #expect(
                failure
                    == ActionFailure(
                        "Couldn’t update flow",
                        detail: "The flow changed. Check its current state and try again."))
            #expect(!coordinator.isBusy(target.seat))
        }
    }
}
