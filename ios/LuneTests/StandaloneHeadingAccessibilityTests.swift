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
        self.machines = machines
        _chats = State(initialValue: chats)
    }

    var body: some View {
        NavigationStack {
            ChatView(machines: machines, chats: $chats)
        }
    }
}

@Suite(.serialized)
@MainActor
struct StandaloneHeadingAccessibilityTests {
    private static let waitsMax = 200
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
                try await until {
                    node(labeled: Self.chatWelcomeHeading, in: window) != nil
                        && node(labeled: Self.chatWelcomeFootnote, in: window) != nil
                }

                let heading = try #require(node(labeled: Self.chatWelcomeHeading, in: window))
                let footnote = try #require(node(labeled: Self.chatWelcomeFootnote, in: window))
                #expect(heading.accessibilityTraits.contains(.header))
                #expect(!footnote.accessibilityTraits.contains(.header))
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
                try await until {
                    node(labeled: Self.machineOnboardingHeading, in: window) != nil
                        && node(labeled: Self.machineOnboardingBody, in: window) != nil
                        && sectionHeaderNode(labeled: "Add a machine", in: window) != nil
                }

                let heading = try #require(
                    node(labeled: Self.machineOnboardingHeading, in: window))
                let bodyCopy = try #require(node(labeled: Self.machineOnboardingBody, in: window))
                let addHeader = try #require(
                    sectionHeaderNode(labeled: "Add a machine", in: window))
                #expect(heading.accessibilityTraits.contains(.header))
                #expect(!bodyCopy.accessibilityTraits.contains(.header))
                #expect(addHeader.accessibilityTraits.contains(.header))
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
                try await until {
                    sectionHeaderNode(labeled: "Watched", in: window) != nil
                }

                let watchedHeader = try #require(sectionHeaderNode(labeled: "Watched", in: window))
                #expect(watchedHeader.accessibilityTraits.contains(.header))
                #expect(node(labeled: Self.machineOnboardingHeading, in: window) == nil)
            }
        }
    }

    private func withEmptyLuned(_ body: (Luned) async throws -> Void) async throws {
        let suiteName = "lune-tests-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }
        let model = Model(
            machines: [], inbox: [], flows: [], needs: [], subscriptions: [])
        let luned = Luned(
            defaults: defaults,
            visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
            gatherWindow: .milliseconds(10),
            initialVisits: FakeVisits(),
            gatherCompute: { _ in model })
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

    private func until(_ reached: () -> Bool) async throws {
        for _ in 0..<Self.waitsMax where !reached() {
            try await Task.sleep(for: .milliseconds(10))
        }
        try #require(reached())
    }

    private func node(labeled label: String, in window: UIWindow) -> NSObject? {
        accessibilityNodes(in: window).first { $0.accessibilityLabel == label }
    }

    private func sectionHeaderNode(labeled label: String, in window: UIWindow) -> NSObject? {
        accessibilityNodes(in: window).first {
            $0.accessibilityLabel?.localizedCaseInsensitiveCompare(label) == .orderedSame
        }
    }

    private func accessibilityNodes(in root: NSObject) -> [NSObject] {
        var stack: [NSObject] = [root]
        var nodes: [NSObject] = []
        var visitedCount = 0

        while let object = stack.popLast() {
            precondition(
                visitedCount < Self.visitedNodesMax,
                "accessibility hierarchy exceeded traversal bound"
            )
            visitedCount += 1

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
        assert(nodes.count <= visitedCount)
        return nodes
    }
}
