import SwiftUI
import Testing
import UIKit

@testable import Lune

private struct StagedComposer: View {
    let outbox: Outbox
    let locksEverything: Bool
    var typeSize: DynamicTypeSize = .large
    @State private var dictation = VoiceDictation()
    @FocusState private var typing: Bool

    var body: some View {
        AskComposer(
            outbox: outbox, dictation: dictation, prompt: "Reply", access: .locked,
            typing: $typing, send: {}, toggleDictation: {}
        )
        .dynamicTypeSize(typeSize)
        .disabled(locksEverything)
        .environment(AnnouncementBus(deliver: { _ in }))
    }
}

@MainActor
struct AskComposerTests {
    private static let waitsMax = 200

    private func field(in view: UIView) -> UITextView? {
        if let field = view as? UITextView { return field }
        for child in view.subviews {
            if let field = field(in: child) { return field }
        }
        return nil
    }

    private func isTouchable(_ field: UITextView, in window: UIWindow) -> Bool {
        let center = field.convert(CGPoint(x: field.bounds.midX, y: field.bounds.midY), to: window)
        return window.hitTest(center, with: nil)?.isDescendant(of: field) ?? false
    }

    private func withField(
        of composer: StagedComposer, _ body: (UITextView, UIWindow) async throws -> Void
    ) async throws {
        let scene = try #require(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(rootView: composer)
        window.makeKeyAndVisible()
        defer { window.isHidden = true }
        for _ in 0..<Self.waitsMax where field(in: window)?.bounds.isEmpty ?? true {
            try await Task.sleep(for: .milliseconds(10))
        }
        let field = try #require(field(in: window))
        try #require(!field.bounds.isEmpty)
        try await body(field, window)
    }

    @Test func aDraftCanBeEditedWhileSendingIsNotEnabled() async throws {
        let outbox = Outbox()
        outbox.typed = "draft"
        let composer = StagedComposer(outbox: outbox, locksEverything: false)
        try await withField(of: composer) { field, window in
            #expect(isTouchable(field, in: window))
            #expect(field.becomeFirstResponder())
            field.insertText(" reply")
            for _ in 0..<Self.waitsMax where outbox.typed == "draft" {
                try await Task.sleep(for: .milliseconds(10))
            }
            #expect(outbox.typed.contains(" reply"))
        }
    }

    @Test func aDisabledComposerTakesNoTouches() async throws {
        let composer = StagedComposer(outbox: Outbox(), locksEverything: true)
        try await withField(of: composer) { field, window in
            #expect(!isTouchable(field, in: window))
        }
    }

    @Test func aDraftCanBeEditedAtAccessibilityDynamicType() async throws {
        let outbox = Outbox()
        outbox.typed = "draft"
        let composer = StagedComposer(
            outbox: outbox, locksEverything: false, typeSize: .accessibility5)
        try await withField(of: composer) { field, window in
            #expect(isTouchable(field, in: window))
            #expect(field.becomeFirstResponder())
            field.insertText(" reply")
            for _ in 0..<Self.waitsMax where outbox.typed == "draft" {
                try await Task.sleep(for: .milliseconds(10))
            }
            #expect(outbox.typed.contains(" reply"))
        }
    }
}
