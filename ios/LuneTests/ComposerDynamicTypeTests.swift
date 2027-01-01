import SwiftUI
import Testing
import UIKit

@testable import Lune

@Suite(.serialized)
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
        let modes: [(ComposerAccess, (() -> Void)?)] = [
            (.full, nil), (.locked, {}), (.draftOnly, {}),
        ]

        for (access, stop) in modes {
            let standardUnfocused = try await measureAskComposer(
                typeSize: .large, focused: false, access: access, stop: stop)
            let xxxLargeUnfocused = try await measureAskComposer(
                typeSize: .xxxLarge, focused: false, access: access, stop: stop)
            let standardFocused = try await measureAskComposer(
                typeSize: .large, focused: true, access: access, stop: stop)

            assertAskComposerHorizontal(
                unfocused: standardUnfocused, focused: standardFocused)
            #expect(xxxLargeUnfocused.fittedSize.width <= Self.narrowWidth)
            #expect(xxxLargeUnfocused.trailingInset >= Palette.Spacing.touchTarget * 2)

            for size in [DynamicTypeSize.accessibility1, .accessibility5] {
                let stackedUnfocused = try await measureAskComposer(
                    typeSize: size, focused: false, access: access, stop: stop)
                let stackedFocused = try await measureAskComposer(
                    typeSize: size, focused: true, access: access, stop: stop)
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
            typeSize: .large, focused: false, access: .draftOnly, stop: {})

        for size in [DynamicTypeSize.large, .xxxLarge, .accessibility5] {
            let stackedUnfocused = try await measureAskComposer(
                typeSize: size, focused: false, access: .queueOnly, stop: {})
            let stackedFocused = try await measureAskComposer(
                typeSize: size, focused: true, access: .queueOnly, stop: {})
            assertAskComposerStacked(
                unfocused: stackedUnfocused,
                focused: stackedFocused,
                comparedTo: standardUnfocused
            )
        }
    }

    @Test func askComposerKeepsEditingWhenTurnFinishes() async throws {
        let draft = "Draft reply"
        let outbox = Outbox()
        outbox.typed = draft
        let probe = FocusProbe()

        func composer(access: ComposerAccess, stop: (() -> Void)?) -> some View {
            StagedAskComposer(
                outbox: outbox, access: access, stop: stop,
                onTypingChange: { probe.isTyping = $0 }
            )
            .frame(width: Self.narrowWidth)
            .dynamicTypeSize(.large)
        }

        let host = UIHostingController(rootView: composer(access: .queueOnly, stop: {}))
        let window = try makeWindow(for: host)
        defer {
            window.endEditing(true)
            window.isHidden = true
        }

        let field = try await awaitTextView(in: window)
        try await focus(field, probe: probe)
        let stackedWidth = field.bounds.width
        let selection = NSRange(location: 2, length: 3)
        field.selectedRange = selection
        try #require(field.selectedRange == selection)

        host.rootView = composer(access: .full, stop: nil)
        host.view.layoutIfNeeded()
        let updated = try await awaitTextView(in: window)
        #expect(updated.bounds.width < stackedWidth)
        #expect(probe.isTyping)
        #expect(updated.isFirstResponder)
        #expect(updated.selectedRange == selection)
        #expect(updated.text == draft)
        #expect(outbox.typed == draft)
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
        access: ComposerAccess,
        stop: (() -> Void)?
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
        return try await measureHosted(view, focusProbe: focused ? probe : nil)
    }

    private func measureNewAgentPromptRow(
        typeSize: DynamicTypeSize
    ) async throws -> ComposerMeasurement {
        let outbox = Outbox()
        outbox.typed = "Investigate the failure"
        let view = StagedNewAgentPromptRow(outbox: outbox)
            .frame(width: Self.narrowWidth)
            .dynamicTypeSize(typeSize)
        return try await measureHosted(view, focusProbe: nil)
    }

    private func focus(_ field: UITextView, probe: FocusProbe) async throws {
        try #require(field.becomeFirstResponder())
        for _ in 0..<Self.waitsMax where !probe.isTyping {
            try await Task.sleep(for: .milliseconds(10))
        }
        try #require(probe.isTyping)
    }

    private func makeWindow<Content: View>(for host: UIHostingController<Content>) throws
        -> UIWindow
    {
        let scene = try #require(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        host.safeAreaRegions = []
        let fitted = host.sizeThatFits(
            in: CGSize(width: Self.narrowWidth, height: CGFloat.greatestFiniteMagnitude))
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: Self.narrowWidth, height: fitted.height)
        window.rootViewController = host
        window.makeKeyAndVisible()
        return window
    }

    private func measureHosted<Content: View>(
        _ view: Content,
        focusProbe: FocusProbe?
    ) async throws -> ComposerMeasurement {
        let host = UIHostingController(rootView: view)
        let window = try makeWindow(for: host)
        defer {
            window.endEditing(true)
            window.isHidden = true
        }

        let field = try await awaitTextView(in: window)
        if let focusProbe {
            try await focus(field, probe: focusProbe)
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
    let access: ComposerAccess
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
