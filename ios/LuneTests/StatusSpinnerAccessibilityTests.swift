import Foundation
import SwiftUI
import Testing
import UIKit

@testable import Lune

@MainActor
struct StatusSpinnerAccessibilityTests {
    private static let waitsMax = 200

    @Test func inlineBusyLabelHidesDecorativeProgressViewFromVoiceOver() async throws {
        try await expectSingleAccessibilityLabel(
            "Closing…",
            for: InlineBusyLabel("Closing…", announces: false))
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
        let scene = try #require(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(rootView: view)
        window.isHidden = false
        defer { window.isHidden = true }

        for _ in 0..<Self.waitsMax where accessibilityNodes(in: window).isEmpty {
            try await Task.sleep(for: .milliseconds(10))
        }

        let nodes = accessibilityNodes(in: window)
        try #require(!nodes.isEmpty)
        #expect(nodes.count == 1)
        #expect(nodes.compactMap(\.accessibilityLabel) == [expectedLabel])
    }

    private func accessibilityNodes(in root: Any) -> [NSObject] {
        guard let object = root as? NSObject else { return [] }
        var nodes = object.isAccessibilityElement ? [object] : []
        if let children = object.accessibilityElements, !children.isEmpty {
            nodes.append(contentsOf: children.flatMap(accessibilityNodes))
        } else if let view = object as? UIView {
            nodes.append(contentsOf: view.subviews.flatMap(accessibilityNodes))
        }
        return nodes
    }
}
