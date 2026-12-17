import LunePhone
import SwiftUI
import UIKit

struct TerminalFont {
    static let readable: CGFloat = 11
    static let largest: CGFloat = 28
    static let smallest: CGFloat = 2
    static let step: CGFloat = 2
    static let sideMax: UInt16 = terminalSideMax()

    private static let measured: CGFloat = 100
    private static let measuring = UIFont.monospacedSystemFont(ofSize: measured, weight: .regular)
    static let advance = ("M" as NSString).size(withAttributes: [.font: measuring]).width / measured
    static let leading = measuring.lineHeight / measured

    static func cell(_ size: CGFloat) -> CGSize {
        CGSize(width: size * advance, height: size * leading)
    }

    static func clamped(_ size: CGFloat) -> CGFloat {
        min(max(size, smallest), largest)
    }

    static func zoomedIn(from size: CGFloat) -> CGFloat {
        clamped(size + step)
    }

    static func zoomedOut(from size: CGFloat) -> CGFloat {
        clamped(size - step)
    }

    static func fitting(_ columns: UInt16, in width: CGFloat) -> CGFloat {
        let fit = width / (CGFloat(max(columns, 1)) * advance)
        return clamped(fit)
    }

    static func cells(in bounds: CGSize, fontSize: CGFloat) -> TerminalSize? {
        guard bounds.width.isFinite, bounds.height.isFinite, fontSize.isFinite,
            bounds.width > 0, bounds.height > 0, fontSize > 0
        else {
            return nil
        }
        let cell = cell(fontSize)
        guard cell.width.isFinite, cell.height.isFinite, cell.width > 0, cell.height > 0 else {
            return nil
        }
        let limit = CGFloat(sideMax)
        let rawColumns = floor(bounds.width / cell.width)
        let rawRows = floor(bounds.height / cell.height)
        guard rawColumns >= 1, rawRows >= 1 else { return nil }
        let columns = UInt16(min(rawColumns, limit))
        let rows = UInt16(min(rawRows, limit))
        return try? TerminalSize(columns: columns, rows: rows)
    }
}

struct TerminalInput {
    let typed: (String) -> Void
    let deleted: () -> Void
    let scroll: (Int32) -> Void
    let keystrokes: UInt64
}

struct Pull: Equatable {
    let pastTop: CGFloat
    let pastBottom: CGFloat
}

struct TerminalScreen: View {
    let grid: TerminalGrid
    @Binding var size: CGFloat
    @Binding var typing: Bool
    @Binding var viewport: TerminalSize?
    let holdingSize: Bool
    let input: TerminalInput?
    @Environment(\.accessibilityVoiceOverEnabled) private var voiceOverEnabled
    @Environment(\.accessibilitySwitchControlEnabled) private var switchControlEnabled
    @State private var pinched: CGFloat = 1
    @State private var pulled = false
    @State private var followUntil: ContinuousClock.Instant?
    @State private var visibleRows: Range<Int>?

    private static let cursorAt = "cursor"
    private static let pullFar: CGFloat = 48
    private static let echoWait = Duration.seconds(1)

    private static func visibleHeight(_ geometry: ScrollGeometry) -> CGFloat {
        geometry.containerSize.height - geometry.contentInsets.top - geometry.contentInsets.bottom
    }

    var body: some View {
        GeometryReader { outer in
            let shown = TerminalFont.clamped(size * pinched)
            let cell = TerminalFont.cell(shown)
            let fit = TerminalFont.fitting(grid.width, in: outer.size.width)
            let cells = TerminalFont.cells(in: outer.size, fontSize: size)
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
                        if holdingSize {
                            size = TerminalFont.readable
                        } else {
                            size = abs(size - fit) < 0.5 ? TerminalFont.readable : fit
                        }
                    }
                    .onTapGesture { typing = input != nil }
                    .accessibilityRepresentation {
                        accessibilityContent(cell)
                    }
                }
                .scrollBounceBehavior(.always, axes: .vertical)
                .background(Color(grid.background))
                .simultaneousGesture(
                    MagnifyGesture()
                        .onChanged { pinched = $0.magnification }
                        .onEnded { ended in
                            size = TerminalFont.clamped(size * ended.magnification)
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
                .onScrollGeometryChange(for: Pull.self) { geometry in
                    let insets = geometry.contentInsets
                    let down = geometry.contentOffset.y + insets.top
                    let visible = TerminalScreen.visibleHeight(geometry)
                    let lowest = max(geometry.contentSize.height - visible, 0)
                    return Pull(pastTop: -down, pastBottom: down - lowest)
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
                .onChange(of: cells) { _, updated in
                    viewport = updated
                }
                .onAppear {
                    viewport = cells
                    reader.scrollTo(TerminalScreen.cursorAt, anchor: .center)
                }
            }
            .overlay(alignment: .top) { scrolledBack }
            .toolbar {
                TerminalControls(grid: grid, size: $size, scroll: input?.scroll)
            }
            .background {
                if let input {
                    KeyInput(typing: $typing, typed: input.typed, deleted: input.deleted)
                        .frame(width: 0, height: 0)
                }
            }
        }
    }

    @ViewBuilder
    private func accessibilityContent(_ cell: CGSize) -> some View {
        if voiceOverEnabled || switchControlEnabled {
            lines(cell)
        } else {
            Color.clear
                .accessibilityElement()
                .accessibilityLabel("Terminal")
                .accessibilityActions {
                    if input != nil {
                        Button(typing ? "Hide keyboard" : "Show keyboard") {
                            typing.toggle()
                        }
                    }
                }
        }
    }

    private func lines(_ cell: CGSize) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            ForEach(grid.rows.indices, id: \.self) { index in
                Text(spoken(index))
                    .frame(
                        width: cell.width * CGFloat(grid.width), height: cell.height,
                        alignment: .leading
                    )
                    .accessibilityActions {
                        if input != nil {
                            Button(typing ? "Hide keyboard" : "Show keyboard") {
                                typing.toggle()
                            }
                        }
                    }
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Terminal")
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
            HStack(spacing: 8) {
                Text("\(grid.scrolledBack) of \(grid.scrollback) lines back")
                    .font(.caption)
                if let input {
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
            .buttonStyle(.borderless)
            .font(.caption)
            .padding(.horizontal, 12)
            .padding(.vertical, input == nil ? 6 : 0)
            .background(Palette.surface, in: Capsule())
            .padding(.top, 8)
        }
    }

    private func pulledTo(_ pull: Pull, scroll: (Int32) -> Void) {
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
    let deleted: () -> Void

    func makeUIView(context: Context) -> KeyField {
        KeyField()
    }

    func updateUIView(_ field: KeyField, context: Context) {
        field.typed = typed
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

    override func resignFirstResponder() -> Bool {
        let resigned = super.resignFirstResponder()
        if resigned {
            left()
        }
        return resigned
    }
}
