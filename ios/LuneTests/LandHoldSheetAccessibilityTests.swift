import LunePhone
import SwiftUI
import Testing
import UIKit

@testable import Lune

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
    private static let nodesVisitedMax = 4_096

    private func flowEntry(worktree: UInt64, name: String) -> FlowEntry {
        sampleFlowEntry(
            worktree: worktree,
            worktreeName: name,
            state: .running,
            detail: nil,
            since: nil)
    }

    private func accessibilityNodes(in root: Any) -> [NSObject] {
        guard let initial = root as? NSObject else { return [] }
        var nodes: [NSObject] = []
        var stack: [NSObject] = [initial]
        var visited = 0
        while let object = stack.popLast() {
            precondition(visited < Self.nodesVisitedMax, "accessibility tree exceeded visit bound")
            visited += 1
            if object.isAccessibilityElement {
                nodes.append(object)
                continue
            }
            if let children = object.accessibilityElements, !children.isEmpty {
                for child in children.reversed() {
                    if let childObject = child as? NSObject {
                        stack.append(childObject)
                    }
                }
            } else if let view = object as? UIView {
                for subview in view.subviews.reversed() {
                    stack.append(subview)
                }
            }
        }
        return nodes
    }

    private func optionNode(named headline: String, in window: UIWindow) -> NSObject? {
        accessibilityNodes(in: window).first {
            ($0.accessibilityLabel ?? "").contains(headline)
        }
    }

    private func fieldNode(labeled label: String, in window: UIWindow) -> NSObject? {
        accessibilityNodes(in: window).first {
            $0.accessibilityLabel == label && !$0.accessibilityTraits.contains(.header)
        }
    }

    private func buttonNode(labeled label: String, in window: UIWindow) -> NSObject? {
        accessibilityNodes(in: window).first {
            $0.accessibilityLabel == label && $0.accessibilityTraits.contains(.button)
        }
    }

    private func textNode(containing text: String, in window: UIWindow) -> NSObject? {
        accessibilityNodes(in: window).first {
            ($0.accessibilityLabel ?? "").contains(text)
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
        defer {
            window.rootViewController = nil
            window.isHidden = true
        }
        try await until {
            stage.flows.allSatisfy { optionNode(named: $0.headline, in: window) != nil }
        }
        try await body(window)
    }

    private func withSheet(
        existingHold: LandHoldDraft? = nil,
        machines: [Machine] = [emptyMachine("mac", reached: .reached)],
        flows: [FlowEntry]? = nil,
        expectedFieldLabel: String,
        _ body: (UIWindow) async throws -> Void
    ) async throws {
        let resolvedFlows = flows ?? [flowEntry(worktree: 2, name: "feat-other")]
        try await withLuned(
            watching: "mac",
            machines: machines,
            flows: resolvedFlows
        ) { luned in
            let scene = try #require(
                UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
            let window = UIWindow(windowScene: scene)
            window.rootViewController = UIHostingController(
                rootView: LandHoldSheet(
                    title: "Hold before land",
                    message: "Pause feat before landing until released.",
                    submitLabel: "Save hold",
                    seat: WorktreeSeat(machine: "mac", worktree: 1),
                    existingHold: existingHold,
                    options: { EmptyView() },
                    onSubmit: { _ in },
                    onCancel: {}
                )
                .environment(luned)
                .environment(SensoryBus())
            )
            window.isHidden = false
            defer {
                window.rootViewController = nil
                window.isHidden = true
            }
            try await until {
                fieldNode(labeled: expectedFieldLabel, in: window) != nil
                    && buttonNode(labeled: "Save hold", in: window) != nil
            }
            try await body(window)
        }
    }

    @Test func manualHoldFieldExposesExplicitPromptedTextFieldLabel() async throws {
        try await withSheet(
            expectedFieldLabel: "Hold reason"
        ) { window in
            let field = try #require(fieldNode(labeled: "Hold reason", in: window))
            #expect(!field.accessibilityTraits.contains(.header))
            #expect(fieldNode(labeled: "Optional hold reason", in: window) == nil)
            let submit = try #require(buttonNode(labeled: "Save hold", in: window))
            #expect(!submit.accessibilityTraits.contains(.notEnabled))
        }
    }

    @Test func existingWorktreeIsSelectedAndCannotBeResubmittedUnchanged() async throws {
        try await withSheet(
            existingHold: .landAfter(.flow(worktree: 2)),
            expectedFieldLabel: "Pull request"
        ) { window in
            let option = try #require(optionNode(named: "feat-other", in: window))
            #expect(option.accessibilityTraits.contains(.selected))
            let submit = try #require(buttonNode(labeled: "Save hold", in: window))
            #expect(submit.accessibilityTraits.contains(.notEnabled))
        }
    }

    @Test func landAfterFieldExposesExplicitPromptedTextFieldLabel() async throws {
        try await withSheet(
            existingHold: .landAfter(.typed("#42")),
            expectedFieldLabel: "Pull request"
        ) { window in
            let field = try #require(fieldNode(labeled: "Pull request", in: window))
            #expect(!field.accessibilityTraits.contains(.header))
            #expect(fieldNode(labeled: "PR #N or URL", in: window) == nil)
            let footer = LandAfterChoice.footerText(hasActiveFlows: true)
            #expect(textNode(containing: footer, in: window) != nil)
        }
    }

    @Test func landAfterFooterOmitsActiveFlowCopyWhenNoActiveFlowsExist() async throws {
        try await withSheet(
            existingHold: .landAfter(.typed("#42")),
            flows: [],
            expectedFieldLabel: "Pull request"
        ) { window in
            let footer = LandAfterChoice.footerText(hasActiveFlows: false)
            #expect(textNode(containing: footer, in: window) != nil)
            #expect(textNode(containing: "pick an active flow below", in: window) == nil)
        }
    }

    @Test func offlineMachineDisablesSubmitAndShowsOfflineNotice() async throws {
        let offline = emptyMachine("mac", reached: .unreached(why: Explained("lost"), since: nil))
        try await withSheet(
            machines: [offline],
            expectedFieldLabel: "Hold reason"
        ) { window in
            let submit = try #require(buttonNode(labeled: "Save hold", in: window))
            #expect(submit.accessibilityTraits.contains(.notEnabled))
            #expect(textNode(containing: "mac", in: window) != nil)
            #expect(textNode(containing: "lost", in: window) != nil)
        }
    }

    @Test func reachingMachineDisablesSubmitAndShowsReachingNotice() async throws {
        let reaching = emptyMachine("mac", reached: .reaching)
        try await withSheet(
            machines: [reaching],
            expectedFieldLabel: "Hold reason"
        ) { window in
            let submit = try #require(buttonNode(labeled: "Save hold", in: window))
            #expect(submit.accessibilityTraits.contains(.notEnabled))
            #expect(textNode(containing: "mac", in: window) != nil)
            #expect(textNode(containing: "Reaching…", in: window) != nil)
        }
    }

    @Test func missingMachineDisablesSubmitAndShowsBlockedReason() async throws {
        try await withSheet(
            machines: [],
            expectedFieldLabel: "Hold reason"
        ) { window in
            let submit = try #require(buttonNode(labeled: "Save hold", in: window))
            #expect(submit.accessibilityTraits.contains(.notEnabled))
            #expect(textNode(containing: "The phone no longer shows mac.", in: window) != nil)
        }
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
