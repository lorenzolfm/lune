import Foundation
import LunePhone
import SwiftUI
import Testing
import UIKit

@testable import Lune

private struct StagedChatView: View {
    let machines: [MachineReach]
    @State private var chats: ChatHistory

    init(machines: [MachineReach], chats: ChatHistory) {
        precondition(!machines.isEmpty, "staged chat view requires at least one machine")
        precondition(chats.current != nil, "staged chat view requires an active thread")
        self.machines = machines
        _chats = State(initialValue: chats)
    }

    var body: some View {
        NavigationStack {
            ChatView(machines: machines, chats: $chats)
        }
    }
}

private enum LabelMatch {
    case exact
    case caseInsensitive
}

private struct ChatWelcomeNodes {
    let heading: NSObject
    let footnote: NSObject
}

private struct MachineOnboardingNodes {
    let heading: NSObject
    let bodyCopy: NSObject
    let addHeader: NSObject
}

private struct WatchedMachineNodes {
    let watchedHeader: NSObject
    let allNodes: [NSObject]
}

@Suite(.serialized)
@MainActor
struct StandaloneHeadingAccessibilityTests {
    private static let waitsMax = 200
    private static let waitInterval = Duration.milliseconds(10)
    private static let visitedNodesMax = 4_096

    private static let chatWelcomeHeading = "Who would you like to chat with?"
    private static let chatWelcomeFootnote =
        "Chat uses messages only. Start an agent in Work to edit files."
    private static let machineOnboardingHeading = "Connect to your desktop"
    private static let machineOnboardingBody =
        "Watch agents and terminals running on your computer over Tailscale. Make sure Tailscale is active on both devices, then scan a pairing QR code or add your machine's name below."

    @Test func chatWelcomeHeadingExposesHeaderTraitAndBodyCopyDoesNot() async throws {
        try await withLuned(
            watching: "mac",
            machines: [emptyMachine("mac", reached: .reached)]
        ) { luned in
            var chats = ChatHistory()
            chats.pick("mac", .claudeCode)
            let view = StagedChatView(
                machines: [MachineReach(name: "mac", via: "mac", reached: .reached)],
                chats: chats
            )
            .environment(luned)
            .environment(AnnouncementBus(deliver: { _ in }))

            try await withMountedWindow(view) { window in
                let matched = try await waitFor(in: window) { nodes -> ChatWelcomeNodes? in
                    guard
                        let heading = node(labeled: Self.chatWelcomeHeading, in: nodes),
                        let footnote = node(labeled: Self.chatWelcomeFootnote, in: nodes)
                    else { return nil }
                    return ChatWelcomeNodes(heading: heading, footnote: footnote)
                }

                #expect(matched.heading.accessibilityTraits.contains(.header))
                #expect(!matched.footnote.accessibilityTraits.contains(.header))
            }
        }
    }

    @Test func machineOnboardingHeadingExposesHeaderTraitAndBodyCopyDoesNot() async throws {
        try await withEmptyLuned { luned in
            let view = NavigationStack {
                MachineView()
            }
            .environment(luned)
            .environment(PairingCoordinator())
            .environment(SensoryBus())
            .environment(AnnouncementBus(deliver: { _ in }))

            try await withMountedWindow(view) { window in
                let matched = try await waitFor(in: window) { nodes -> MachineOnboardingNodes? in
                    guard
                        let heading = node(labeled: Self.machineOnboardingHeading, in: nodes),
                        let bodyCopy = node(labeled: Self.machineOnboardingBody, in: nodes),
                        let addHeader = node(
                            labeled: "Add a machine",
                            matching: .caseInsensitive,
                            in: nodes
                        )
                    else { return nil }
                    return MachineOnboardingNodes(
                        heading: heading, bodyCopy: bodyCopy, addHeader: addHeader)
                }

                #expect(matched.heading.accessibilityTraits.contains(.header))
                #expect(!matched.bodyCopy.accessibilityTraits.contains(.header))
                #expect(matched.addHeader.accessibilityTraits.contains(.header))
            }
        }
    }

    @Test func machineViewWithWatchedHostOmitsOnboardingHeadingAndKeepsSectionHeader()
        async throws
    {
        try await withLuned(
            watching: "mac",
            machines: [emptyMachine("mac", reached: .reached)]
        ) { luned in
            let view = NavigationStack {
                MachineView()
            }
            .environment(luned)
            .environment(PairingCoordinator())
            .environment(SensoryBus())
            .environment(AnnouncementBus(deliver: { _ in }))

            try await withMountedWindow(view) { window in
                let matched = try await waitFor(in: window) { nodes -> WatchedMachineNodes? in
                    guard
                        let watchedHeader = node(
                            labeled: "Watched",
                            matching: .caseInsensitive,
                            in: nodes
                        )
                    else { return nil }
                    return WatchedMachineNodes(watchedHeader: watchedHeader, allNodes: nodes)
                }

                #expect(matched.watchedHeader.accessibilityTraits.contains(.header))
                #expect(node(labeled: Self.machineOnboardingHeading, in: matched.allNodes) == nil)
            }
        }
    }

    private func withEmptyLuned(_ body: (Luned) async throws -> Void) async throws {
        let suiteName = "lune-tests-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let luned = Luned(
            defaults: defaults,
            visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
            gatherWindow: .milliseconds(10),
            initialVisits: Visits.kept(visits: []),
            gatherCompute: { _ in nil })
        assert(luned.reaches.isEmpty)
        assert(!luned.hasModel)
        try await body(luned)
    }

    private func withMountedWindow<Content: View>(
        _ content: Content,
        _ body: (UIWindow) async throws -> Void
    ) async throws {
        let scene = try #require(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(rootView: content)
        window.isHidden = false
        defer {
            window.isHidden = true
            window.rootViewController = nil
        }

        try await body(window)
    }

    private func waitFor<Value>(
        in window: UIWindow,
        _ resolve: ([NSObject]) -> Value?
    ) async throws -> Value {
        precondition(Self.waitsMax > 0, "wait bound must be positive")
        for _ in 0..<Self.waitsMax {
            if let value = resolve(accessibilityNodes(in: window)) {
                return value
            }
            try await Task.sleep(for: Self.waitInterval)
        }
        return try #require(resolve(accessibilityNodes(in: window)))
    }

    private func node(
        labeled label: String,
        matching match: LabelMatch = .exact,
        in nodes: [NSObject]
    ) -> NSObject? {
        precondition(!label.isEmpty, "accessibility label query must not be empty")
        switch match {
        case .exact:
            return nodes.first { $0.accessibilityLabel == label }
        case .caseInsensitive:
            return nodes.first {
                $0.accessibilityLabel?.localizedCaseInsensitiveCompare(label) == .orderedSame
            }
        }
    }

    private func accessibilityNodes(in root: NSObject) -> [NSObject] {
        var stack: [NSObject] = [root]
        var visited: Set<ObjectIdentifier> = []
        var nodes: [NSObject] = []
        var visitedCount = 0

        while let object = stack.popLast() {
            precondition(
                visitedCount < Self.visitedNodesMax,
                "accessibility hierarchy exceeded traversal bound"
            )
            visitedCount += 1

            guard visited.insert(ObjectIdentifier(object)).inserted else {
                continue
            }
            if object.isAccessibilityElement {
                nodes.append(object)
            }
            if let children = object.accessibilityElements, !children.isEmpty {
                for case let element as NSObject in children.reversed() {
                    stack.append(element)
                }
            } else if let view = object as? UIView {
                for subview in view.subviews.reversed() {
                    stack.append(subview)
                }
            }
        }
        assert(visited.count <= visitedCount)
        assert(nodes.count <= visited.count)
        return nodes
    }
}
