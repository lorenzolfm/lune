import LunePhone
import SwiftUI
import Testing
import UIKit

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
        landAfter: String? = nil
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
            landAfter: "#42"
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

@MainActor
@Observable
private final class LandAfterStage {
    let flows: [FlowEntry]
    var after: LandAfterChoice

    init(flows: [FlowEntry], after: LandAfterChoice) {
        self.flows = flows
        self.after = after
    }
}

private struct StagedLandAfterOptions: View {
    @Bindable var stage: LandAfterStage

    var body: some View {
        VStack {
            LandAfterFlowOptions(flows: stage.flows, after: $stage.after)
        }
    }
}

@MainActor
struct LandHoldSheetAccessibilityTests {
    private static let waitsMax = 200

    private func flowEntry(worktree: UInt64, name: String) -> FlowEntry {
        let running = Flow(
            harness: .claudeCode,
            harnessNext: nil,
            flowName: "pr",
            title: nil,
            progress: "1/3",
            activeView: nil,
            since: nil,
            badge: "running",
            state: .running,
            detail: nil,
            awaitingIdle: nil,
            limitResetsAt: nil,
            controls: [],
            interactive: false,
            overnight: false,
            pendingLandHold: nil,
            landHoldEditable: false,
            upNext: nil,
            startAfter: nil,
            landAfter: nil)
        return FlowEntry(
            machine: "mac",
            project: ProjectTag(id: 1, name: "lune", colour: .blue),
            worktree: worktree,
            worktreeName: name,
            flow: running,
            terminal: nil)
    }

    private func accessibilityNodes(in root: Any) -> [NSObject] {
        guard let object = root as? NSObject else { return [] }
        var nodes: [NSObject] = []
        if object.isAccessibilityElement {
            nodes.append(object)
        }
        if let children = object.accessibilityElements, !children.isEmpty {
            for child in children {
                nodes.append(contentsOf: accessibilityNodes(in: child))
            }
        } else if let view = object as? UIView {
            for subview in view.subviews {
                nodes.append(contentsOf: accessibilityNodes(in: subview))
            }
        }
        return nodes
    }

    private func optionNode(named headline: String, in window: UIWindow) -> NSObject? {
        accessibilityNodes(in: window).first {
            ($0.accessibilityLabel ?? "").contains(headline)
        }
    }

    private func until(_ reached: () -> Bool) async throws {
        for _ in 0..<Self.waitsMax where !reached() {
            try await Task.sleep(for: .milliseconds(10))
        }
        try #require(reached())
    }

    private func withStage(
        _ stage: LandAfterStage,
        _ body: (UIWindow) async throws -> Void
    ) async throws {
        let scene = try #require(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(
            rootView: StagedLandAfterOptions(stage: stage))
        window.isHidden = false
        defer { window.isHidden = true }
        try await until {
            stage.flows.allSatisfy { optionNode(named: $0.headline, in: window) != nil }
        }
        try await body(window)
    }

    @Test func activeFlowOptionsExposeSelectedTraitWithoutSelectedInLabel() async throws {
        let first = flowEntry(worktree: 1, name: "feat-first")
        let second = flowEntry(worktree: 2, name: "feat-second")
        let stage = LandAfterStage(flows: [first, second], after: .flow(worktree: 1))

        try await withStage(stage) { window in
            let firstNode = try #require(optionNode(named: first.headline, in: window))
            let secondNode = try #require(optionNode(named: second.headline, in: window))
            let firstSelectedLabel = firstNode.accessibilityLabel
            let secondUnselectedLabel = secondNode.accessibilityLabel
            #expect(firstNode.accessibilityTraits.contains(.selected))
            #expect(!(firstSelectedLabel ?? "").contains("Selected"))
            #expect(!secondNode.accessibilityTraits.contains(.selected))

            stage.after = .flow(worktree: 2)
            try await until {
                let firstSelected =
                    optionNode(named: first.headline, in: window)?.accessibilityTraits.contains(
                        .selected) ?? true
                let secondSelected =
                    optionNode(named: second.headline, in: window)?.accessibilityTraits.contains(
                        .selected) ?? false
                return !firstSelected && secondSelected
            }
            let updatedFirst = try #require(optionNode(named: first.headline, in: window))
            let updatedSecond = try #require(optionNode(named: second.headline, in: window))
            #expect(updatedFirst.accessibilityLabel == firstSelectedLabel)
            #expect(updatedSecond.accessibilityLabel == secondUnselectedLabel)
            #expect(!(updatedSecond.accessibilityLabel ?? "").contains("Selected"))

            stage.after.typedText = "#42"
            try await until {
                let firstSelected =
                    optionNode(named: first.headline, in: window)?.accessibilityTraits.contains(
                        .selected) ?? true
                let secondSelected =
                    optionNode(named: second.headline, in: window)?.accessibilityTraits.contains(
                        .selected) ?? true
                return !firstSelected && !secondSelected
            }
        }
    }
}
