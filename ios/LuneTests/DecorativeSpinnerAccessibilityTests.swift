import SwiftUI
import Testing
import UIKit

@testable import Lune

@Suite(.serialized)
@MainActor
struct DecorativeSpinnerAccessibilityTests {
    private static let waitsMax = 200
    private static let visitedNodesMax = 1_024

    @Test func decorativeSpinnerHidesEveryConfigurationFromVoiceOver() async throws {
        let configurations: [(ControlSize?, Color?)] = [
            (nil, nil),
            (.small, nil),
            (nil, Palette.mute),
            (.mini, Palette.mute),
        ]
        for (controlSize, tint) in configurations {
            let nodes = try await mountedAccessibilityNodes(
                HStack(spacing: 8) {
                    DecorativeSpinner(controlSize: controlSize, tint: tint)
                    Text("Working…")
                }
            )
            #expect(nodes.count == 1)
            #expect(nodes.compactMap(\.accessibilityLabel) == ["Working…"])
        }
    }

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

    @Test func errorNoticeRetryingHidesDecorativeSpinnerFromVoiceOver() async throws {
        let nodes = try await mountedAccessibilityNodes(
            ErrorNotice("Request failed", retry: {}, retryStatus: .retrying))
        #expect(nodes.count == 2)
        #expect(nodes.compactMap(\.accessibilityLabel) == ["Error: Request failed", "Retrying…"])
    }

    private func mountedAccessibilityNodes<Content: View>(
        _ content: Content
    ) async throws -> [NSObject] {
        let scene = try #require(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(rootView: content)
        window.isHidden = false
        defer {
            window.isHidden = true
            window.rootViewController = nil
        }

        for _ in 0..<Self.waitsMax {
            let nodes = accessibilityNodes(in: window)
            if !nodes.isEmpty {
                return nodes
            }
            try await Task.sleep(for: .milliseconds(10))
        }

        let nodes = accessibilityNodes(in: window)
        try #require(!nodes.isEmpty)
        return nodes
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
