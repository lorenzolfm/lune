import SwiftUI
import Testing
import UIKit

@testable import Lune

@MainActor
struct ComposerDynamicTypeTests {
    private static let waitsMax = 200
    private static let nodesMax = 4096
    private static let narrowWidth: CGFloat = 320
    private static let layoutTolerance: CGFloat = 2

    private final class FocusProbe {
        var isTyping = false
    }

    private struct ComposerMeasurement {
        let fittedSize: CGSize
        let containerFrame: CGRect
        let fieldFrame: CGRect

        var leadingInset: CGFloat { fieldFrame.minX - containerFrame.minX }
        var trailingInset: CGFloat { containerFrame.maxX - fieldFrame.maxX }
        var bottomInset: CGFloat { containerFrame.maxY - fieldFrame.maxY }
    }

    @Test func askComposerStacksControlsAtAccessibilityDynamicType() async throws {
        let stops: [(() -> Void)?] = [nil, {}]

        for stop in stops {
            let standardUnfocused = try await measureAskComposer(
                typeSize: .large, focused: false, stop: stop)
            let xxxLargeUnfocused = try await measureAskComposer(
                typeSize: .xxxLarge, focused: false, stop: stop)
            let standardFocused = try await measureAskComposer(
                typeSize: .large, focused: true, stop: stop)

            assertAskComposerHorizontal(
                unfocused: standardUnfocused, focused: standardFocused)
            #expect(xxxLargeUnfocused.fittedSize.width <= Self.narrowWidth)
            #expect(xxxLargeUnfocused.trailingInset >= Palette.Spacing.touchTarget * 2)

            for size in [DynamicTypeSize.accessibility1, .accessibility5] {
                let stackedUnfocused = try await measureAskComposer(
                    typeSize: size, focused: false, stop: stop)
                let stackedFocused = try await measureAskComposer(
                    typeSize: size, focused: true, stop: stop)
                assertAskComposerStacked(
                    unfocused: stackedUnfocused,
                    focused: stackedFocused,
                    comparedTo: standardUnfocused
                )
            }
        }
    }

    @Test func askComposerStacksControlsInQueueMode() async throws {
        let standardUnfocused = try await measureAskComposer(
            typeSize: .large, focused: false, stop: {})

        for size in [DynamicTypeSize.large, .xxxLarge] {
            let stackedUnfocused = try await measureAskComposer(
                typeSize: size, focused: false, stop: {}, access: .queueOnly)
            let stackedFocused = try await measureAskComposer(
                typeSize: size, focused: true, stop: {}, access: .queueOnly)
            assertAskComposerStacked(
                unfocused: stackedUnfocused,
                focused: stackedFocused,
                comparedTo: standardUnfocused
            )
        }
    }

    @Test func newAgentPromptRowStacksAtAccessibilityDynamicType() async throws {
        let standardLarge = try await measureNewAgentPromptRow(typeSize: .large)
        let standardXXXLarge = try await measureNewAgentPromptRow(typeSize: .xxxLarge)

        for standard in [standardLarge, standardXXXLarge] {
            #expect(standard.fittedSize.width <= Self.narrowWidth)
            #expect(standard.trailingInset >= Palette.Spacing.touchTarget)
            #expect(standard.bottomInset < Palette.Spacing.touchTarget)
        }

        for size in [DynamicTypeSize.accessibility1, .accessibility5] {
            let stacked = try await measureNewAgentPromptRow(typeSize: size)
            #expect(stacked.fittedSize.width <= Self.narrowWidth)
            #expect(stacked.fieldFrame.width > standardLarge.fieldFrame.width)
            #expect(stacked.trailingInset <= Self.layoutTolerance)
            #expect(stacked.bottomInset >= Palette.Spacing.touchTarget)
        }
    }

    private func assertAskComposerHorizontal(
        unfocused: ComposerMeasurement,
        focused: ComposerMeasurement
    ) {
        #expect(unfocused.fittedSize.width <= Self.narrowWidth)
        #expect(focused.fittedSize.width <= Self.narrowWidth)
        #expect(unfocused.trailingInset >= Palette.Spacing.touchTarget * 2)
        #expect(unfocused.bottomInset < Palette.Spacing.touchTarget)
        #expect(focused.leadingInset - unfocused.leadingInset >= Palette.Spacing.touchTarget)
        #expect(focused.fieldFrame.width < unfocused.fieldFrame.width)
    }

    private func assertAskComposerStacked(
        unfocused: ComposerMeasurement,
        focused: ComposerMeasurement,
        comparedTo standard: ComposerMeasurement
    ) {
        #expect(unfocused.fittedSize.width <= Self.narrowWidth)
        #expect(focused.fittedSize.width <= Self.narrowWidth)
        #expect(unfocused.fieldFrame.width > standard.fieldFrame.width)
        #expect(focused.fieldFrame.width > standard.fieldFrame.width)
        #expect(unfocused.trailingInset < Palette.Spacing.touchTarget)
        #expect(unfocused.bottomInset >= Palette.Spacing.touchTarget)
        #expect(focused.bottomInset >= Palette.Spacing.touchTarget)
        #expect(abs(focused.leadingInset - unfocused.leadingInset) <= Self.layoutTolerance)
        #expect(abs(focused.fieldFrame.width - unfocused.fieldFrame.width) <= Self.layoutTolerance)
    }

    private func measureAskComposer(
        typeSize: DynamicTypeSize,
        focused: Bool,
        stop: (() -> Void)?,
        access: ComposerAccess = .full
    ) async throws -> ComposerMeasurement {
        let outbox = Outbox()
        outbox.typed = "Draft reply"
        let probe = FocusProbe()
        let view = StagedAskComposer(
            outbox: outbox,
            access: access,
            stop: stop,
            onTypingChange: { probe.isTyping = $0 }
        )
        .frame(width: Self.narrowWidth)
        .dynamicTypeSize(typeSize)
        return try await measureHosted(view, focusField: focused, focusProbe: probe)
    }

    private func measureNewAgentPromptRow(
        typeSize: DynamicTypeSize
    ) async throws -> ComposerMeasurement {
        let outbox = Outbox()
        outbox.typed = "Investigate the failure"
        let view = StagedNewAgentPromptRow(outbox: outbox)
            .frame(width: Self.narrowWidth)
            .dynamicTypeSize(typeSize)
        return try await measureHosted(view, focusField: false, focusProbe: nil)
    }

    private func measureHosted<Content: View>(
        _ view: Content,
        focusField: Bool,
        focusProbe: FocusProbe?
    ) async throws -> ComposerMeasurement {
        let scene = try #require(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let host = UIHostingController(rootView: view)
        host.safeAreaRegions = []
        let fitted = host.sizeThatFits(
            in: CGSize(width: Self.narrowWidth, height: CGFloat.greatestFiniteMagnitude))
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: Self.narrowWidth, height: fitted.height)
        window.rootViewController = host
        window.makeKeyAndVisible()
        defer {
            window.endEditing(true)
            window.isHidden = true
        }

        let field = try await awaitTextView(in: window)
        if focusField {
            try #require(field.becomeFirstResponder())
            if let focusProbe {
                for _ in 0..<Self.waitsMax where !focusProbe.isTyping {
                    try await Task.sleep(for: .milliseconds(10))
                }
                try #require(focusProbe.isTyping)
            }
            for _ in 0..<5 {
                let updatedFitted = host.sizeThatFits(
                    in: CGSize(width: Self.narrowWidth, height: CGFloat.greatestFiniteMagnitude))
                window.frame = CGRect(
                    x: 0, y: 0, width: Self.narrowWidth, height: updatedFitted.height)
                window.layoutIfNeeded()
                try await Task.sleep(for: .milliseconds(10))
            }
        }
        window.layoutIfNeeded()
        let finalFitted = host.sizeThatFits(
            in: CGSize(width: Self.narrowWidth, height: CGFloat.greatestFiniteMagnitude))
        window.frame = CGRect(x: 0, y: 0, width: Self.narrowWidth, height: finalFitted.height)
        window.layoutIfNeeded()
        let fieldFrame = field.convert(field.bounds, to: window)
        let containerFrame = CGRect(origin: .zero, size: window.bounds.size)
        return ComposerMeasurement(
            fittedSize: finalFitted,
            containerFrame: containerFrame,
            fieldFrame: fieldFrame
        )
    }

    private func awaitTextView(in window: UIWindow) async throws -> UITextView {
        for _ in 0..<Self.waitsMax where firstTextView(in: window)?.bounds.isEmpty ?? true {
            try await Task.sleep(for: .milliseconds(10))
        }
        let field = try #require(firstTextView(in: window))
        try #require(!field.bounds.isEmpty)
        return field
    }

    private func firstTextView(in root: UIView) -> UITextView? {
        var stack: [UIView] = [root]
        for _ in 0..<Self.nodesMax {
            guard let current = stack.popLast() else { return nil }
            if let textView = current as? UITextView { return textView }
            stack.append(contentsOf: current.subviews.reversed())
        }
        return nil
    }
}

private struct StagedAskComposer: View {
    let outbox: Outbox
    var access: ComposerAccess = .full
    let stop: (() -> Void)?
    let onTypingChange: (Bool) -> Void
    @State private var dictation = VoiceDictation()
    @FocusState private var typing: Bool

    var body: some View {
        AskComposer(
            outbox: outbox,
            dictation: dictation,
            prompt: "Ask",
            access: access,
            typing: $typing,
            send: {},
            toggleDictation: {},
            stop: stop
        )
        .onChange(of: typing) { _, isTyping in
            onTypingChange(isTyping)
        }
        .environment(AnnouncementBus(deliver: { _ in }))
    }
}

private struct StagedNewAgentPromptRow: View {
    let outbox: Outbox
    @State private var dictation = VoiceDictation()
    @FocusState private var focusedField: Int?

    var body: some View {
        NewAgentPromptRow(
            prompt: "Message Claude",
            outbox: outbox,
            dictation: dictation,
            canDictate: true,
            focusedField: $focusedField,
            field: 0,
            startDictation: {}
        )
    }
}
