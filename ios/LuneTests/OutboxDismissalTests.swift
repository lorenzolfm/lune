import LunePhone
import SwiftUI
import Testing
import UIKit

@testable import Lune

private struct OutboxDismissalFailureError: Error {}

@Suite(.serialized)
@MainActor
struct OutboxDismissalTests {
    private static let waitsMax = 200
    private static let visitedNodesMax = 1_024

    @Test func dismissFailureClearsFailedWhilePreservingDraftAndOtherStates() async {
        let outbox = Outbox()
        outbox.dismissFailure()
        #expect(outbox.outgoing == .typing)

        outbox.typed = "keep me"
        let failed = await outbox.send { _ in throw OutboxDismissalFailureError() }
        #expect(failed == .failed)

        outbox.dismissFailure()
        #expect(outbox.outgoing == .typing)
        #expect(outbox.typed == "keep me")
        #expect(outbox.ready)

        outbox.typed = "hello"
        let sent = await outbox.send { _ in
            outbox.dismissFailure()
            #expect(outbox.locked)
            #expect(outbox.outgoing == .sending(words: "hello"))
        }
        #expect(sent == .sent)
        outbox.dismissFailure()
        #expect(outbox.outgoing == .sent(words: "hello"))
    }

    @Test func clearingDraftClearsFailureWhilePreservingNonEmptyEditsAndSentState() async {
        let outbox = Outbox()
        outbox.typed = "helo"
        let first = await outbox.send { _ in throw OutboxDismissalFailureError() }
        #expect(first == .failed)

        outbox.typed = "hello"
        guard case .failed(let words, _) = outbox.outgoing else {
            Issue.record("expected non-empty edit to preserve failure, not \(outbox.outgoing)")
            return
        }
        #expect(words == "helo")

        outbox.typed = ""
        #expect(outbox.outgoing == .typing)

        outbox.typed = "again"
        let second = await outbox.send { _ in throw OutboxDismissalFailureError() }
        #expect(second == .failed)

        outbox.typed = "  \n\t "
        #expect(outbox.outgoing == .typing)

        outbox.typed = "delivered"
        let sent = await outbox.send { _ in }
        #expect(sent == .sent)
        outbox.typed = "follow up"
        outbox.typed = ""
        #expect(outbox.outgoing == .sent(words: "delivered"))
    }

    @Test func loadingOrReplacingDraftClearsFailureAndRefusesLockedOrConflictingWrites() async {
        let outbox = Outbox()
        outbox.typed = "original"
        let first = await outbox.send { _ in throw OutboxDismissalFailureError() }
        #expect(first == .failed)

        #expect(!outbox.loadDraft("other"))
        #expect(outbox.typed == "original")
        guard case .failed = outbox.outgoing else {
            Issue.record("expected rejected loadDraft to preserve failure, not \(outbox.outgoing)")
            return
        }

        #expect(outbox.loadDraft("original"))
        #expect(outbox.typed == "original")
        #expect(outbox.outgoing == .typing)

        outbox.typed = "stale"
        let second = await outbox.send { _ in throw OutboxDismissalFailureError() }
        #expect(second == .failed)

        #expect(outbox.replaceDraft("replacement"))
        #expect(outbox.typed == "replacement")
        #expect(outbox.outgoing == .typing)

        outbox.typed = "  \n "
        #expect(outbox.loadDraft("from blank"))
        #expect(outbox.typed == "from blank")
        #expect(outbox.outgoing == .typing)

        let sent = await outbox.send { _ in
            #expect(!outbox.replaceDraft("clobber"))
            #expect(!outbox.loadDraft("from blank"))
            #expect(!outbox.loadDraft("other"))
            #expect(outbox.typed == "from blank")
            #expect(outbox.outgoing == .sending(words: "from blank"))
        }
        #expect(sent == .sent)
        #expect(outbox.typed.isEmpty)
    }

    @Test func outboxNoteOmitsRetryWhenConstructedWithoutRetryAndShowsDismiss() async throws {
        let outbox = Outbox()
        outbox.typed = "blocked reply"
        let outcome = await outbox.send { _ in throw OutboxDismissalFailureError() }
        #expect(outcome == .failed)
        guard case .failed(_, let why) = outbox.outgoing else {
            Issue.record("expected failed state, not \(outbox.outgoing)")
            return
        }

        let dismissOnlyNodes = try await mountedAccessibilityNodes(OutboxNote(outbox: outbox))
        #expect(
            dismissOnlyNodes.compactMap(\.accessibilityLabel) == ["Error: \(why)", "Dismiss"]
        )

        let retryAndDismissNodes = try await mountedAccessibilityNodes(
            OutboxNote(outbox: outbox, enabled: true, retry: {})
        )
        #expect(
            retryAndDismissNodes.compactMap(\.accessibilityLabel)
                == ["Error: \(why)", "Retry", "Dismiss"]
        )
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
