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
    let grid: TerminalGrid
    let font: TerminalFont
    @Binding var textSize: TerminalTextSize
    @Binding var typing: Bool
    @Binding var viewport: TerminalSize?
    let holdingSize: Bool
    let isActive: Bool
    let input: TerminalInput?
    @Environment(\.accessibilityVoiceOverEnabled) private var voiceOverEnabled
    @Environment(\.accessibilitySwitchControlEnabled) private var switchControlEnabled
    @State private var pinched: CGFloat = 1
    @State private var pulled = false
    @State private var followUntil: ContinuousClock.Instant?
    @State private var visibleRows: Range<Int>?
    @State private var scrollbackStatus: String?

    private static let cursorAt = "cursor"
    private static let pullFar: CGFloat = 48
    private static let echoWait = Duration.seconds(1)
    private static let scrollbackDebounce = Duration.milliseconds(400)

    private static func visibleHeight(_ geometry: ScrollGeometry) -> CGFloat {
        geometry.containerSize.height - geometry.contentInsets.top - geometry.contentInsets.bottom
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
                        GridCanvas(grid: grid, size: shown, cell: cell, visibleRows: visibleRows)
                            .frame(
                                width: cell.width * CGFloat(grid.width),
                                height: cell.height * CGFloat(grid.rows.count))
                        if let cursor = grid.cursor {
                            VStack(alignment: .leading, spacing: 0) {
                                Color.clear
                                    .frame(width: 1, height: CGFloat(cursor.row) * cell.height)
                                HStack(spacing: 0) {
                                    Color.clear
                                        .frame(
                                            width: CGFloat(cursor.column) * cell.width, height: 1)
                                    Color.clear
                                        .frame(width: cell.width, height: cell.height)
                                        .id(TerminalScreen.cursorAt)
                                }
                            }
                        }
                    }
                    .contentShape(Rectangle())
                    .onTapGesture(count: 2) {
                        textSize = font.toggledFit(
                            from: textSize, columns: grid.width, in: outer.size.width,
                            holdingSize: holdingSize)
                    }
                    .onTapGesture { typing = isActive && input != nil }
                    .accessibilityRepresentation {
                        accessibilityContent(
                            cell,
                            scrollToCursor: {
                                reader.scrollTo(TerminalScreen.cursorAt, anchor: .center)
                            })
                    }
                }
                .scrollBounceBehavior(.always, axes: .vertical)
                .background(Color(grid.background))
                .simultaneousGesture(
                    MagnifyGesture()
                        .onChanged { value in
                            if value.magnification.isFinite, value.magnification > 0 {
                                pinched = value.magnification
                            }
                        }
                        .onEnded { ended in
                            textSize = font.pinched(from: textSize, by: ended.magnification)
                            pinched = 1
                        }
                )
                .onScrollGeometryChange(for: Range<Int>.self) { geometry in
                    let top = geometry.contentOffset.y + geometry.contentInsets.top
                    let height = TerminalScreen.visibleHeight(geometry)
                    return TerminalViewport.visibleRowRange(
                        top: top, height: height, rowHeight: cell.height,
                        rowCount: grid.rows.count)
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
                    if typing {
                        if after < before {
                            reader.scrollTo(TerminalScreen.cursorAt)
                        }
                    }
                }
                .onChange(of: input?.keystrokes) {
                    followUntil = .now + TerminalScreen.echoWait
                }
                .onChange(of: grid.cursor) {
                    if let followUntil, ContinuousClock.now < followUntil {
                        reader.scrollTo(TerminalScreen.cursorAt)
                    }
                }
                .onChange(of: measured) { _, updated in
                    viewport = updated
                }
                .onAppear {
                    viewport = measured
                    reader.scrollTo(TerminalScreen.cursorAt, anchor: .center)
                }
            }
            .overlay(alignment: .top) { scrolledBack }
            .onChange(of: grid.scrolledBack) { previous, current in
                if current > 0 {
                    scrollbackStatus = "\(current) of \(grid.scrollback) lines back"
                } else if previous > 0 {
                    scrollbackStatus = "Returned to live view"
                }
            }
            .announceStatus(
                scrollbackStatus, priority: .default,
                debounce: TerminalScreen.scrollbackDebounce)
            .toolbar {
                if isActive {
                    TerminalControls(
                        grid: grid, font: font, textSize: $textSize,
                        scroll: input?.scroll, paste: input?.pasted)
                }
            }
            .background {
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
    @ViewBuilder
    private func accessibilityContent(
        _ cell: CGSize,
        scrollToCursor: @escaping () -> Void
    ) -> some View {
        if voiceOverEnabled || switchControlEnabled {
            lines(cell, scrollToCursor: scrollToCursor)
        } else {
            Color.clear
                .accessibilityElement()
                .accessibilityLabel("Terminal")
                .accessibilityActions {
                    terminalAccessibilityActions(scrollToCursor: scrollToCursor)
                }
        }
    }

    private func lines(_ cell: CGSize, scrollToCursor: @escaping () -> Void) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            ForEach(grid.rows.indices, id: \.self) { index in
                Text(spoken(index))
                    .frame(
                        width: cell.width * CGFloat(grid.width), height: cell.height,
                        alignment: .leading
                    )
                    .accessibilityActions {
                        terminalAccessibilityActions(scrollToCursor: scrollToCursor)
                    }
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Terminal")
    }

    @ViewBuilder
    private func terminalAccessibilityActions(scrollToCursor: @escaping () -> Void) -> some View {
        if let input {
            Button(typing ? "Hide keyboard" : "Show keyboard") {
                typing.toggle()
            }
            Button("Paste", action: input.pasted)
            if !grid.atOldest {
                Button("Page up") {
                    input.scroll(grid.halfPage)
                }
            }
            if grid.scrolledBack > 0 {
                Button("Page down") {
                    input.scroll(-grid.halfPage)
                }
                Button("Jump to live output") {
                    input.scroll(grid.toNow)
                }
            }
        }
        if grid.cursor != nil {
            Button("Jump to cursor", action: scrollToCursor)
        }
    }

    private func spoken(_ index: Int) -> String {
        let text = grid.rows[index].text
        let line = text.isEmpty ? "Blank line" : text
        guard let cursor = grid.cursor, Int(cursor.row) == index else { return line }
        return "\(line), cursor at column \(Int(cursor.column) + 1)"
    }

    @ViewBuilder
    private var scrolledBack: some View {
        if grid.scrolledBack > 0 {
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 8) {
                    scrolledBackLabel
                        .fixedSize()
                    if let input {
                        scrolledBackButtons(input)
                    }
                }
                VStack(spacing: 4) {
                    scrolledBackLabel
                        .multilineTextAlignment(.center)
                        .fixedSize(horizontal: false, vertical: true)
                    if let input {
                        scrolledBackButtons(input)
                    }
                }
            }
            .buttonStyle(.borderless)
            .font(.caption)
            .padding(.horizontal, 12)
            .padding(.vertical, input == nil ? 6 : 4)
            .background(Palette.surface, in: RoundedRectangle(cornerRadius: 16))
            .padding(.horizontal, 8)
            .padding(.top, 8)
        }
    }

    private var scrolledBackLabel: some View {
        Text("\(grid.scrolledBack) of \(grid.scrollback) lines back")
            .font(.caption)
    }

    private func scrolledBackButtons(_ input: TerminalInput) -> some View {
        HStack(spacing: 8) {
            Button {
                input.scroll(grid.halfPage)
            } label: {
                Label("Page up", systemImage: "chevron.up")
                    .labelStyle(.iconOnly)
                    .touchTarget()
            }
            .disabled(grid.atOldest)
            Button {
                input.scroll(-grid.halfPage)
            } label: {
                Label("Page down", systemImage: "chevron.down")
                    .labelStyle(.iconOnly)
                    .touchTarget()
            }
            Button {
                input.scroll(grid.toNow)
            } label: {
                Text("Now")
                    .font(.caption.bold())
                    .touchTarget()
            }
        }
    }

    private func pulledTo(_ pull: Overscroll, scroll: (Int32) -> Void) {
        let far = TerminalScreen.pullFar
        if pull.pastTop < far / 2 && pull.pastBottom < far / 2 {
            pulled = false
            return
        }
        guard !pulled else { return }
        let page = grid.halfPage
        if pull.pastTop >= far {
            pulled = true
            scroll(page)
        } else if pull.pastBottom >= far && grid.scrolledBack > 0 {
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
