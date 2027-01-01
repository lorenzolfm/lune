import SwiftUI
import Testing
import UIKit

@testable import Lune

@Suite(.serialized)
@MainActor
struct TouchTargetAccessibilityTests {
    @Test func plainCaptionTouchTargetButtonMeetsMinimumHitTarget() async throws {
        let nodes = try await MountedAccessibility.nodes(
            TouchTargetButton("Open Settings") {}
                .font(.caption.weight(.semibold))
                .buttonStyle(.borderless)
        )
        #expect(nodes.count == 1)
        let button = try #require(nodes.first { $0.accessibilityLabel == "Open Settings" })
        expectMinimumButtonHitTarget(button)
    }

    @Test func systemImageDestructiveTouchTargetButtonMeetsMinimumHitTarget() async throws {
        let nodes = try await MountedAccessibility.nodes(
            TouchTargetButton(
                "Escape",
                systemImage: "escape",
                role: .destructive,
                expandedAlignment: .leading
            ) {}
            .frame(width: 240)
        )
        #expect(nodes.count == 1)
        let button = try #require(nodes.first { $0.accessibilityLabel == "Escape" })
        expectMinimumButtonHitTarget(button)
        #expect(button.accessibilityFrame.width >= 200)
    }

    @Test func prominentTouchTargetButtonMeetsMinimumHitTarget() async throws {
        let nodes = try await MountedAccessibility.nodes(
            TouchTargetButton("Open Settings") {}
                .prominentAction()
        )
        #expect(nodes.count == 1)
        let button = try #require(nodes.first { $0.accessibilityLabel == "Open Settings" })
        expectMinimumButtonHitTarget(button)
    }

    @Test func customLabelTouchTargetButtonMeetsMinimumHitTarget() async throws {
        let nodes = try await MountedAccessibility.nodes(
            TouchTargetButton(
                action: {},
                label: {
                    Text("Retry")
                        .font(.caption2)
                }
            )
            .buttonStyle(.borderless)
        )
        #expect(nodes.count == 1)
        let button = try #require(nodes.first { $0.accessibilityLabel == "Retry" })
        expectMinimumButtonHitTarget(button)
    }

    @Test func dictationNoticeRowButtonsMeetMinimumHitTarget() async throws {
        let notice = DictationNotice(
            message: "Allow microphone access in Settings to dictate.",
            opensSettings: true
        )
        let nodes = try await MountedAccessibility.nodes(
            DictationNoticeRow(notice: notice, dismiss: {})
                .padding()
        )
        let openSettings = try #require(nodes.first { $0.accessibilityLabel == "Open Settings" })
        let dismiss = try #require(nodes.first { $0.accessibilityLabel == "Dismiss notice" })
        expectMinimumButtonHitTarget(openSettings)
        expectMinimumButtonHitTarget(dismiss)
    }

    @Test func workUnavailableNoticeRefreshButtonMeetsMinimumHitTarget() async throws {
        let nodes = try await MountedAccessibility.nodes(
            WorkUnavailableNotice(machine: "studio", state: .removed, refresh: {})
        )
        let refresh = try #require(nodes.first { $0.accessibilityLabel == "Refresh" })
        expectMinimumButtonHitTarget(refresh)
    }

    @Test func workUnavailableNoticeRefreshingButtonMeetsMinimumHitTarget() async throws {
        let nodes = try await MountedAccessibility.nodes(
            WorkUnavailableNotice(
                machine: "studio", state: .removed, isRefreshing: true, refresh: {}
            )
        )
        let refreshing = try #require(nodes.first { $0.accessibilityLabel == "Refreshing…" })
        expectMinimumButtonHitTarget(refreshing)
    }

    private func expectMinimumButtonHitTarget(_ node: MountedAccessibility.Node) {
        #expect(node.accessibilityTraits.contains(.button))
        #expect(node.accessibilityFrame.width >= Palette.Spacing.touchTarget)
        #expect(node.accessibilityFrame.height >= Palette.Spacing.touchTarget)
    }
}

@MainActor
enum MountedAccessibility {
    struct Node {
        let accessibilityLabel: String?
        let accessibilityFrame: CGRect
        let accessibilityTraits: UIAccessibilityTraits

        init(_ element: NSObject) {
            accessibilityLabel = element.accessibilityLabel
            accessibilityFrame = element.accessibilityFrame
            accessibilityTraits = element.accessibilityTraits
        }
    }

    private static let waitsMax = 200
    private static let visitedNodesMax = 1_024

    static func nodes<Content: View>(
        _ content: Content
    ) async throws -> [Node] {
        let scene = try #require(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        let quarterPixel = 1 / (4 * window.traitCollection.displayScale)
        let controller = UIHostingController(
            rootView: content.offset(x: quarterPixel, y: quarterPixel))
        window.rootViewController = controller
        window.isHidden = false
        window.layoutIfNeeded()
        controller.view.layoutIfNeeded()
        defer {
            window.isHidden = true
            window.rootViewController = nil
        }

        for _ in 0..<Self.waitsMax {
            window.layoutIfNeeded()
            let nodes = accessibilityNodes(in: window)
            if !nodes.isEmpty,
                nodes.allSatisfy({
                    $0.accessibilityFrame.width > 0 && $0.accessibilityFrame.height > 0
                })
            {
                return nodes
            }
            try await Task.sleep(for: .milliseconds(10))
        }

        let nodes = accessibilityNodes(in: window)
        try #require(!nodes.isEmpty)
        try #require(
            nodes.allSatisfy({
                $0.accessibilityFrame.width > 0 && $0.accessibilityFrame.height > 0
            })
        )
        return nodes
    }

    private static func accessibilityNodes(in root: NSObject) -> [Node] {
        var stack: [NSObject] = [root]
        var nodes: [Node] = []
        var visitedCount = 0

        while let object = stack.popLast() {
            precondition(
                visitedCount < Self.visitedNodesMax,
                "accessibility hierarchy exceeded traversal bound"
            )
            visitedCount += 1

            if object.isAccessibilityElement {
                nodes.append(Node(object))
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
