import Foundation
import SwiftUI
import Testing
import UIKit

@testable import Lune

@Suite(.serialized)
@MainActor
struct DecorativeSpinnerAccessibilityTests {
    private static let waitsMax = 200

    @Test func inlineBusyLabelHidesDecorativeSpinnerFromVoiceOver() async throws {
        let nodes = try await mountedAccessibilityNodes(
            InlineBusyLabel("Marking done…"))
        #expect(nodes.count == 1)
        #expect(nodes.compactMap(\.accessibilityLabel) == ["Marking done…"])
    }

    @Test func dictationStatusStripStartingHidesDecorativeSpinnerFromVoiceOver() async throws {
        let nodes = try await mountedAccessibilityNodes(
            DictationStatusStrip(activity: .starting))
        #expect(nodes.count == 1)
        #expect(nodes.compactMap(\.accessibilityLabel) == ["Starting dictation…"])
    }

    @Test func dictationStatusStripListeningHidesDecorativeDotFromVoiceOver() async throws {
        let nodes = try await mountedAccessibilityNodes(
            DictationStatusStrip(activity: .listening))
        #expect(nodes.count == 1)
        #expect(nodes.compactMap(\.accessibilityLabel) == ["Listening…"])
    }

    @Test func dictationStatusStripFinishingHidesDecorativeSpinnerFromVoiceOver() async throws {
        let nodes = try await mountedAccessibilityNodes(
            DictationStatusStrip(activity: .finishing))
        #expect(nodes.count == 1)
        #expect(nodes.compactMap(\.accessibilityLabel) == ["Finishing dictation…"])
    }

    @Test func reopeningNoticeHidesDecorativeSpinnerFromVoiceOver() async throws {
        let nodes = try await mountedAccessibilityNodes(ReopeningNotice())
        #expect(nodes.count == 1)
        #expect(nodes.compactMap(\.accessibilityLabel) == ["Reconnecting to the terminal"])
    }

    private func mountedAccessibilityNodes<Content: View>(
        _ content: Content
    ) async throws -> [NSObject] {
        let scene = try #require(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(rootView: content)
        window.isHidden = false
        defer { window.isHidden = true }

        for _ in 0..<Self.waitsMax where accessibilityNodes(in: window).isEmpty {
            try await Task.sleep(for: .milliseconds(10))
        }

        let nodes = accessibilityNodes(in: window)
        try #require(!nodes.isEmpty)
        return nodes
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
