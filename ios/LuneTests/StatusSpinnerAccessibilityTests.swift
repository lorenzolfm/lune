import Foundation
import SwiftUI
import Testing
import UIKit

@testable import Lune

@MainActor
struct StatusSpinnerAccessibilityTests {
    private static let waitsMax = 200
    private static let waitInterval = Duration.milliseconds(10)
    private static let visitedNodesMax = 1024

    @Test func inlineBusyLabelHidesDecorativeProgressViewFromVoiceOver() async throws {
        try await expectSingleAccessibilityLabel(
            "Closing…",
            for: InlineBusyLabel("Closing…"))
    }

    @Test func dictationStartingStripHidesDecorativeProgressViewFromVoiceOver() async throws {
        try await expectSingleAccessibilityLabel(
            "Starting dictation…",
            for: DictationStatusStrip(activity: .starting))
    }

    @Test func dictationListeningStripHidesDecorativeIndicatorFromVoiceOver() async throws {
        try await expectSingleAccessibilityLabel(
            "Listening…",
            for: DictationStatusStrip(activity: .listening))
    }

    @Test func dictationFinishingStripHidesDecorativeProgressViewFromVoiceOver() async throws {
        try await expectSingleAccessibilityLabel(
            "Finishing dictation…",
            for: DictationStatusStrip(activity: .finishing))
    }

    @Test func reopeningNoticeHidesDecorativeProgressViewFromVoiceOver() async throws {
        try await expectSingleAccessibilityLabel(
            "Reconnecting to the terminal",
            for: ReopeningNotice())
    }

    private func expectSingleAccessibilityLabel<Content: View>(
        _ expectedLabel: String,
        for view: Content
    ) async throws {
        try #require(expectedLabel.contains { !$0.isWhitespace })

        let scene = try #require(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(rootView: view)
        window.isHidden = false
        defer {
            window.isHidden = true
            window.rootViewController = nil
        }

        var nodes = try accessibilityNodes(in: window)
        for _ in 0..<Self.waitsMax {
            if !nodes.isEmpty {
                break
            }
            try await Task.sleep(for: Self.waitInterval)
            nodes = try accessibilityNodes(in: window)
        }

        try #require(!nodes.isEmpty)
        #expect(nodes.count == 1)
        #expect(nodes.compactMap(\.accessibilityLabel) == [expectedLabel])
    }

    private func accessibilityNodes(in root: NSObject) throws -> [NSObject] {
        var stack: [NSObject] = [root]
        var visited: Set<ObjectIdentifier> = []
        var nodes: [NSObject] = []

        for _ in 0..<Self.visitedNodesMax {
            guard let object = stack.popLast() else {
                return nodes
            }
            guard visited.insert(ObjectIdentifier(object)).inserted else {
                continue
            }
            if object.isAccessibilityElement {
                nodes.append(object)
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

        try #require(stack.isEmpty)
        return nodes
    }
}
