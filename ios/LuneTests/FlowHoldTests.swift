import LunePhone
import Testing

@testable import Lune

@MainActor
struct FlowHoldTests {
    private func flow(
        named flowName: String = "pr",
        state: FlowState,
        detail: String? = nil,
        controls: [FlowControl] = [],
        pendingLandHold: String? = nil,
        landHoldEditable: Bool = false,
        upNext: UInt32? = nil,
        startAfter: String? = nil,
        landAfter: LandAfter? = nil
    ) -> Flow {
        Flow(
            harness: .claudeCode,
            harnessNext: nil,
            flowName: flowName,
            title: nil,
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
            landHoldEditable: landHoldEditable,
            upNext: upNext,
            startAfter: startAfter,
            landAfter: landAfter)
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
            pendingLandHold: "lands after #42",
            upNext: 1,
            landAfter: .labelOnly(label: "#42")
        )
        #expect(queuedHeld.pendingLandHoldLine == "Lands after #42")

        let paused = flow(
            state: .paused(noticeDismissed: false), detail: "you paused it at review",
            landHoldEditable: true)
        #expect(paused.hasMenuActions)
        #expect(
            paused.holdEditMessage(worktree: "feat")
                == "Pause feat before landing until released.")
    }

    @Test func aTypedPullRequestIsReadAsTheOtherClientsReadIt() {
        let typed = { LandAfterChoice.typed($0).target(among: []) }
        let page = LandAfterTarget.prUrl(url: "https://github.com/lorenzolfm/lune/pull/1606")
        #expect(typed("#42") == .prNumber(number: 42))
        #expect(typed(" #1606 ") == .prNumber(number: 1606))
        #expect(typed("https://github.com/lorenzolfm/lune/pull/1606") == page)
        #expect(typed("github.com/lorenzolfm/lune/pull/1606/files") == page)
        #expect(typed("https://github.com/lorenzolfm/lune/issues/1606") == nil)
        #expect(typed("https://example.com/pull/1606") == nil)
        #expect(typed("#0") == nil)
        #expect(typed("#abc") == nil)
        #expect(typed("") == nil)
    }

    @Test func onlyAFlowThatStillRunsAndLandsCanBeLandedAfter() {
        let entry = { (worktree: UInt64, machine: String, flow: Flow) in
            FlowEntry(
                machine: machine,
                project: ProjectTag(id: 1, name: "lune", colour: .blue),
                worktree: worktree,
                worktreeName: "feat-\(worktree)",
                flow: flow,
                terminal: nil)
        }
        let running = flow(state: .running)
        let flows = [
            entry(1, "mac", running),
            entry(2, "mac", running),
            entry(3, "mac", flow(named: "review", state: .running)),
            entry(4, "mac", flow(named: "fix", state: .running)),
            entry(5, "mac", flow(state: .merged)),
            entry(6, "linux", running),
        ].landingBefore(WorktreeSeat(machine: "mac", worktree: 1))
        #expect(flows.map(\.worktree) == [2])

        var choice = LandAfterChoice.flow(worktree: 2)
        #expect(choice.target(among: flows) == .worktree(id: 2))
        #expect(choice.target(among: []) == nil)
        choice.typedText = ""
        #expect(choice == .flow(worktree: 2))
        choice.typedText = "#7"
        #expect(choice.target(among: flows) == .prNumber(number: 7))
    }

    @Test func onlyNumberedFlowsOfferQueueActionsAndBlockedOnesSayWhatTheyStartAfter() {
        let blocked = flow(state: .queued, upNext: 2, startAfter: "#42")
        #expect(blocked.startAfterLine == "Starts after #42")
        #expect(blocked.canManageQueue)
        #expect(blocked.hasMenuActions)

        let unblocked = flow(state: .queued, upNext: 1)
        #expect(unblocked.startAfterLine == nil)
        #expect(unblocked.canManageQueue)

        let queuedByAnOlderLuned = flow(state: .queued)
        #expect(!queuedByAnOlderLuned.canManageQueue)

        #expect(!flow(state: .running).canManageQueue)

        let done = flow(state: .merged)
        #expect(!done.canManageQueue)
        #expect(!done.hasMenuActions)
    }

    @Test func confirmingReleaseOfAFlowThatIsGoneReportsTheChangeOnce() async throws {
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
        var failures: [String] = []
        let feedback = FlowControlFeedback(
            announcements: AnnouncementBus(),
            onSensory: { _ in },
            onFailure: { failures.append($0) }
        )

        try await withLuned(
            watching: "mac", machines: [emptyMachine("mac", reached: .reached)], flows: []
        ) { luned in
            let coordinator = FlowControlCoordinator()

            coordinator.request(.advance, on: target, in: luned, feedback: feedback)
            #expect(coordinator.pendingReleaseHold == target)

            coordinator.confirmReleaseHold(of: target, in: luned, feedback: feedback)
            #expect(coordinator.pendingReleaseHold == nil)
            #expect(coordinator.isBusy(target.seat))

            for _ in 0..<200 where coordinator.isBusy(target.seat) {
                try? await Task.sleep(for: .milliseconds(5))
            }

            #expect(failures == ["The flow changed. Check its current state and try again."])
            #expect(!coordinator.isBusy(target.seat))
        }
    }
}

extension FlowHoldTests {
    @Test func onlyAnExistingHoldSeedsTheEditor() {
        let heldManual = flow(
            state: .held(noticeDismissed: false), detail: "wait for migration window")
        #expect(heldManual.holdEditTitle == "Edit land hold")
        #expect(heldManual.landHoldDraft == .manual(reason: "wait for migration window"))

        let heldWithoutDetail = flow(state: .held(noticeDismissed: false))
        #expect(heldWithoutDetail.holdEditTitle == "Edit land hold")
        #expect(heldWithoutDetail.landHoldDraft == .manual(reason: ""))

        let pendingManual = flow(
            state: .paused(noticeDismissed: false), detail: "paused at review",
            pendingLandHold: "wait for deploy")
        #expect(pendingManual.holdEditTitle == "Edit land hold")
        #expect(pendingManual.landHoldDraft == .manual(reason: "wait for deploy"))

        let unheld = flow(state: .running, detail: "implementing")
        #expect(unheld.holdEditTitle == "Hold before land")
        #expect(unheld.landHoldDraft == nil)
    }

    @Test func savingAnUnchangedHoldCannotTurnStatusTextIntoAManualReason() throws {
        let held = flow(
            state: .held(noticeDismissed: true),
            detail: "feat-other landed; waiting for a free slot")
        let existing = try #require(held.landHoldDraft)
        #expect(existing.submission(replacing: existing, among: []) == .empty)

        let blank = LandHoldDraft.manual(reason: "")
        #expect(blank.submission(replacing: nil, among: []) == .valid(.manual(reason: "")))
        #expect(blank.submission(replacing: existing, among: []) == .valid(.manual(reason: "")))
        #expect(blank.submission(replacing: blank, among: []) == .empty)
    }

    @Test func landAfterKeepsThePullRequestRepositoryAndSupportsOlderLabels() {
        let url = "https://github.com/other/repo/pull/42"
        let held = flow(
            state: .held(noticeDismissed: false), detail: "waits for other/repo#42 to land",
            landAfter: .pullRequest(label: "other/repo#42", url: url))
        #expect(held.landHoldDraft == .landAfter(.typed(url)))
        #expect(held.holdEditTitle == "Edit land hold")
        #expect(
            held.landHoldDraft?.submission(replacing: nil, among: [])
                == .valid(.landAfter(target: .prUrl(url: url))))
        let invalid = LandHoldDraft.landAfter(.typed("#0"))
        #expect(invalid.submission(replacing: held.landHoldDraft, among: []).error != nil)

        let pending = flow(state: .queued, landAfter: .labelOnly(label: "#42"))
        #expect(pending.landHoldDraft == .landAfter(.typed("#42")))
        #expect(pending.pendingLandHoldLine == "Lands after #42")
        #expect(pending.holdEditTitle == "Edit land hold")
    }

    @Test func aNumberedWorktreeDependencyNeverTurnsIntoAPullRequestOrNamesake() throws {
        let waiting = flow(
            state: .running, pendingLandHold: "lands after #42",
            landAfter: .worktree(label: "#42", id: 2))
        let draft = try #require(waiting.landHoldDraft)
        #expect(waiting.pendingLandHoldLine == "Lands after #42")
        #expect(draft == .landAfter(.flow(worktree: 2)))
        let seat = WorktreeSeat(machine: "mac", worktree: 1)
        let eligible = [
            sampleFlowEntry(worktree: 3, worktreeName: "#42", state: .running),
            sampleFlowEntry(machine: "linux", worktree: 2, state: .running),
            sampleFlowEntry(worktree: 2, state: .merged),
        ].landingBefore(seat)
        #expect(draft.submission(replacing: nil, among: eligible) == .empty)

        let flows =
            eligible + [sampleFlowEntry(worktree: 2, worktreeName: "renamed", state: .running)]
        #expect(draft.submission(replacing: draft, among: flows) == .empty)
        #expect(
            draft.submission(replacing: .manual(reason: ""), among: flows)
                == .valid(.landAfter(target: .worktree(id: 2))))
    }
}
