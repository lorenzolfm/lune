import LunePhone
import SwiftUI
import UIKit

struct TerminalInput {
    let typed: (String) -> Void
    let pasted: () -> Void
    let deleted: () -> Void
    let scroll: (Int32) -> Void
    let keystrokes: UInt64
}

private struct Overscroll: Equatable {
    let pastTop: CGFloat
    let pastBottom: CGFloat
}

struct TerminalScreen: View {
    let store: TerminalGridStore
    let font: TerminalFont
    @Binding var textSize: TerminalTextSize
    @Binding var typing: Bool
    @Binding var viewport: TerminalSize?
    let holdingSize: Bool
    let isActive: Bool
    let input: TerminalInput?
    var surface: UUID?
    @GestureState private var pinched: CGFloat = 1
    @State private var pulled = false
    @State private var followUntil: ContinuousClock.Instant?
    @State private var visibleRows: Range<Int>?

    private static let cursorAt = "cursor"
    private static let pullFar: CGFloat = 48
    private static let echoWait = Duration.seconds(1)

    private static func visibleHeight(_ geometry: ScrollGeometry) -> CGFloat {
        geometry.containerSize.height - geometry.contentInsets.top - geometry.contentInsets.bottom
    }

    static func shouldScrollToCursorOnResize(
        typing: Bool,
        isScrolledBack: Bool,
        before: CGFloat,
        after: CGFloat
    ) -> Bool {
        typing && !isScrolledBack && after < before
    }

    var body: some View {
        GeometryReader { outer in
            let size = font.points(for: textSize)
            let shown = font.shownPoints(for: textSize, magnification: pinched)
            let cell = TerminalFont.cell(shown)
            let cells = TerminalFont.cells(in: outer.size, fontSize: size)
            let measured = isActive ? cells : viewport
            ScrollViewReader { reader in
                ScrollView([.horizontal, .vertical]) {
                    ZStack(alignment: .topLeading) {
                        GridCanvas(store: store, size: shown, cell: cell, visibleRows: visibleRows)
                        TerminalCursorAnchor(
                            store: store,
                            cell: cell,
                            cursorID: TerminalScreen.cursorAt,
                            followUntil: followUntil,
                            scrollToCursor: { reader.scrollTo(TerminalScreen.cursorAt) })
                    }
                    .contentShape(Rectangle())
                    .onTapGesture(count: 2) {
                        textSize = font.toggledFit(
                            from: textSize, columns: store.width, in: outer.size.width,
                            holdingSize: holdingSize)
                    }
                    .onTapGesture { typing = isActive && input != nil }
                    .accessibilityRepresentation {
                        TerminalAccessibilityContent(
                            store: store,
                            cell: cell,
                            visibleRows: visibleRows,
                            typing: $typing,
                            input: input,
                            scrollToCursor: {
                                reader.scrollTo(TerminalScreen.cursorAt, anchor: .center)
                            })
                    }
                }
                .scrollBounceBehavior(.always, axes: .vertical)
                .background { TerminalBackground(store: store) }
                .simultaneousGesture(
                    MagnifyGesture()
                        .updating($pinched) { value, state, _ in
                            TerminalScreen.updatePinch(value.magnification, into: &state)
                        }
                        .onEnded { ended in
                            textSize = font.pinched(from: textSize, by: ended.magnification)
                        }
                )
                .onScrollGeometryChange(for: Range<Int>.self) { geometry in
                    let top = geometry.contentOffset.y + geometry.contentInsets.top
                    let height = TerminalScreen.visibleHeight(geometry)
                    return TerminalViewport.visibleRowRange(
                        top: top, height: height, rowHeight: cell.height,
                        rowCount: store.rowCount)
                } action: { _, updated in
                    visibleRows = updated
                }
                .onScrollGeometryChange(for: Overscroll.self) { geometry in
                    let insets = geometry.contentInsets
                    let down = geometry.contentOffset.y + insets.top
                    let visible = TerminalScreen.visibleHeight(geometry)
                    let lowest = max(geometry.contentSize.height - visible, 0)
                    return Overscroll(pastTop: -down, pastBottom: down - lowest)
                } action: { _, pull in
                    if let input {
                        pulledTo(pull, scroll: input.scroll)
                    }
                }
                .onScrollGeometryChange(for: CGFloat.self) { geometry in
                    TerminalScreen.visibleHeight(geometry)
                } action: { before, after in
                    if TerminalScreen.shouldScrollToCursorOnResize(
                        typing: typing,
                        isScrolledBack: store.isScrolledBack,
                        before: before,
                        after: after
                    ) {
                        reader.scrollTo(TerminalScreen.cursorAt)
                    }
                }
                .onChange(of: input?.keystrokes) {
                    followUntil = .now + TerminalScreen.echoWait
                }
                .onChange(of: measured) { _, updated in
                    viewport = updated
                }
                .onAppear {
                    viewport = measured
                    reader.scrollTo(TerminalScreen.cursorAt, anchor: .center)
                }
                .safeAreaInset(edge: .top, spacing: 0) {
                    TerminalScrolledBackOverlay(store: store, input: input)
                }
            }
            .toolbar {
                if isActive {
                    TerminalControls(
                        store: store, font: font, textSize: $textSize,
                        scroll: input?.scroll, paste: input?.pasted)
                }
            }
            .background {
                TerminalScrollbackAnnouncer(store: store, isActive: isActive, surface: surface)
                if let input {
                    KeyInput(
                        typing: $typing, typed: input.typed,
                        pasted: input.pasted, deleted: input.deleted
                    )
                    .frame(width: 0, height: 0)
                }
            }
        }
    }
}

extension TerminalScreen {
    static func updatePinch(_ magnification: CGFloat, into state: inout CGFloat) {
        if magnification.isFinite, magnification > 0 {
            state = magnification
        }
    }

    private func pulledTo(_ pull: Overscroll, scroll: (Int32) -> Void) {
        let far = TerminalScreen.pullFar
        if pull.pastTop < far / 2 && pull.pastBottom < far / 2 {
            pulled = false
            return
        }
        guard !pulled else { return }
        let page = store.halfPage
        if pull.pastTop >= far {
            pulled = true
            scroll(page)
        } else if pull.pastBottom >= far && store.isScrolledBack {
            pulled = true
            scroll(-page)
        }
    }
}

struct KeyInput: UIViewRepresentable {
    @Binding var typing: Bool
    let typed: (String) -> Void
    let pasted: () -> Void
    let deleted: () -> Void

    func makeUIView(context: Context) -> KeyField {
        KeyField()
    }

    func updateUIView(_ field: KeyField, context: Context) {
        field.typed = typed
        field.pasted = pasted
        field.deleted = deleted
        field.left = { typing = false }
        if typing && !field.isFirstResponder {
            Task { field.becomeFirstResponder() }
        } else if !typing && field.isFirstResponder {
            Task { field.resignFirstResponder() }
        }
    }
}

final class KeyField: UIView, UIKeyInput {
    var typed: (String) -> Void = { _ in }
    var pasted: () -> Void = {}
    var deleted: () -> Void = {}
    var left: () -> Void = {}
    var autocorrectionType = UITextAutocorrectionType.no
    var autocapitalizationType = UITextAutocapitalizationType.none
    var spellCheckingType = UITextSpellCheckingType.no
    var smartQuotesType = UITextSmartQuotesType.no
    var smartDashesType = UITextSmartDashesType.no
    var smartInsertDeleteType = UITextSmartInsertDeleteType.no
    var keyboardType = UIKeyboardType.asciiCapable

    override var canBecomeFirstResponder: Bool { true }

    var hasText: Bool { true }

    func insertText(_ text: String) {
        typed(text)
    }

    func deleteBackward() {
        deleted()
    }

    override func canPerformAction(_ action: Selector, withSender sender: Any?) -> Bool {
        if action == #selector(UIResponderStandardEditActions.paste(_:)) {
            return UIPasteboard.general.hasStrings
        }
        return super.canPerformAction(action, withSender: sender)
    }

    override func paste(_ sender: Any?) {
        pasted()
    }

    override func resignFirstResponder() -> Bool {
        let resigned = super.resignFirstResponder()
        if resigned {
            left()
        }
        return resigned
    }
}
