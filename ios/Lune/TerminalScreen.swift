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

private struct ScrollExtent: Equatable {
    let topInset: CGFloat
    let left: CGFloat
    let top: CGFloat
    let visibleHeight: CGFloat
    let lowestTop: CGFloat

    init(_ geometry: ScrollGeometry) {
        topInset = geometry.contentInsets.top
        left = geometry.contentOffset.x + geometry.contentInsets.leading
        top = geometry.contentOffset.y + topInset
        visibleHeight = geometry.containerSize.height
        lowestTop = max(geometry.contentSize.height - visibleHeight, 0)
    }

    var pastTop: CGFloat { -top }
    var pastBottom: CGFloat { top - lowestTop }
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
    @State private var barTookRoom = false
    @State private var position = ScrollPosition()
    @State private var followUntil: ContinuousClock.Instant?
    @State private var visibleRows: Range<Int>?

    private static let cursorAt = "cursor"
    private static let pullFar: CGFloat = 48
    private static let echoWait = Duration.seconds(1)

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
            let pinch = font.pinchLayout(for: textSize, magnification: pinched)
            let cell = pinch.cell
            let cells = TerminalFont.cells(in: outer.size, fontSize: size)
            let measured = isActive ? cells : viewport
            ScrollViewReader { reader in
                ScrollView([.horizontal, .vertical]) {
                    ZStack(alignment: .topLeading) {
                        GridCanvas(store: store, size: size, visibleRows: visibleRows)
                            .scaleEffect(pinch.scale, anchor: .topLeading)
                            .frame(
                                width: cell.width * CGFloat(store.width),
                                height: cell.height * CGFloat(store.rowCount),
                                alignment: .topLeading)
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
                .scrollPosition($position)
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
                    let extent = ScrollExtent(geometry)
                    return TerminalViewport.visibleRowRange(
                        top: extent.top, height: extent.visibleHeight, rowHeight: cell.height,
                        rowCount: store.rowCount)
                } action: { _, updated in
                    visibleRows = updated
                }
                .onScrollPhaseChange { _, phase in
                    if phase == .interacting {
                        pulled = false
                    }
                }
                .onScrollGeometryChange(for: ScrollExtent.self) { geometry in
                    ScrollExtent(geometry)
                } action: { before, after in
                    if let input {
                        pulledTo(after, scroll: input.scroll)
                    }
                    if TerminalScreen.shouldScrollToCursorOnResize(
                        typing: typing,
                        isScrolledBack: store.isScrolledBack,
                        before: before.visibleHeight,
                        after: after.visibleHeight
                    ) {
                        reader.scrollTo(TerminalScreen.cursorAt)
                    }
                    settleAroundBar(from: before, to: after)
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
                .background { TerminalBackground(store: store) }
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

    private func pulledTo(_ extent: ScrollExtent, scroll: (Int32) -> Void) {
        guard !pulled else { return }
        let far = TerminalScreen.pullFar
        let page = store.halfPage
        if extent.pastTop >= far {
            pulled = true
            scroll(page)
        } else if extent.pastBottom >= far && store.isScrolledBack {
            pulled = true
            scroll(-page)
        }
    }

    private func settleAroundBar(from before: ScrollExtent, to after: ScrollExtent) {
        guard barTookRoom || store.isScrolledBack else { return }
        guard before.topInset != after.topInset else { return }
        barTookRoom = store.isScrolledBack
        let rest = before.top <= 0 ? 0 : min(after.top, after.lowestTop)
        if after.top != rest {
            position.scrollTo(point: CGPoint(x: after.left, y: rest))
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
