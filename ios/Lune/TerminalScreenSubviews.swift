import LunePhone
import SwiftUI

struct TerminalBackground: View {
    let store: TerminalGridStore

    var body: some View {
        Color(store.background)
    }
}

struct TerminalCursorAnchor: View {
    let store: TerminalGridStore
    let cell: CGSize
    let cursorID: String
    let followUntil: ContinuousClock.Instant?
    let scrollToCursor: () -> Void

    var body: some View {
        Group {
            if let cursor = store.cursor {
                VStack(alignment: .leading, spacing: 0) {
                    Color.clear
                        .frame(width: 1, height: CGFloat(cursor.row) * cell.height)
                    HStack(spacing: 0) {
                        Color.clear
                            .frame(width: CGFloat(cursor.column) * cell.width, height: 1)
                        Color.clear
                            .frame(width: cell.width, height: cell.height)
                            .id(cursorID)
                    }
                }
            }
        }
        .onChange(of: store.cursor) {
            if let followUntil, ContinuousClock.now < followUntil {
                scrollToCursor()
            }
        }
    }
}

struct TerminalScrollbackAnnouncer: View {
    let store: TerminalGridStore
    let isActive: Bool
    var surface: UUID?

    var body: some View {
        let scrollback: Scrollback? =
            if isActive {
                store.isScrolledBack
                    ? Scrollback(back: store.scrolledBack, total: store.scrollback)
                    : Scrollback(back: 0, total: 0)
            } else {
                nil
            }
        Color.clear
            .announceScrollback(
                scrollback,
                isActive: isActive,
                surface: surface.map(AnnouncementSurface.borrowed) ?? .owned()
            )
    }
}

struct TerminalScrolledBackOverlay: View {
    let store: TerminalGridStore
    let input: TerminalInput?

    var body: some View {
        if store.isScrolledBack {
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
            .controlBorder(cornerRadius: 16, selected: false)
            .padding(.horizontal, 8)
            .padding(.top, 8)
            .padding(.bottom, 4)
        }
    }

    private var scrolledBackLabel: some View {
        Text("\(store.scrolledBack) of \(store.scrollback) lines back")
            .font(.caption)
    }

    private func scrolledBackButtons(_ input: TerminalInput) -> some View {
        HStack(spacing: 8) {
            Button {
                input.scroll(store.halfPage)
            } label: {
                Label("Page up", systemImage: "chevron.up")
                    .labelStyle(.iconOnly)
                    .touchTarget()
            }
            .disabled(store.atOldest)
            Button {
                input.scroll(-store.halfPage)
            } label: {
                Label("Page down", systemImage: "chevron.down")
                    .labelStyle(.iconOnly)
                    .touchTarget()
            }
            Button {
                input.scroll(store.toNow)
            } label: {
                Text("Now")
                    .font(.caption.bold())
                    .touchTarget()
            }
        }
    }
}

@ViewBuilder
private func terminalAccessibilityActions(
    store: TerminalGridStore,
    typing: Binding<Bool>,
    input: TerminalInput?,
    scrollToCursor: @escaping () -> Void
) -> some View {
    if let input {
        Button(typing.wrappedValue ? "Hide keyboard" : "Show keyboard") {
            typing.wrappedValue.toggle()
        }
        Button("Paste", action: input.pasted)
        if !store.atOldest {
            Button("Page up") {
                input.scroll(store.halfPage)
            }
        }
        if store.isScrolledBack {
            Button("Page down") {
                input.scroll(-store.halfPage)
            }
            Button("Jump to live output") {
                input.scroll(store.toNow)
            }
        }
    }
    if store.hasCursor {
        Button("Jump to cursor", action: scrollToCursor)
    }
}

struct TerminalAccessibilityContent: View {
    let store: TerminalGridStore
    let cell: CGSize
    let visibleRows: Range<Int>?
    @Binding var typing: Bool
    let input: TerminalInput?
    let scrollToCursor: () -> Void
    @Environment(\.accessibilityVoiceOverEnabled) private var voiceOverEnabled
    @Environment(\.accessibilitySwitchControlEnabled) private var switchControlEnabled

    var body: some View {
        if voiceOverEnabled || switchControlEnabled {
            TerminalAccessibilityRows(
                store: store,
                cell: cell,
                visibleRows: visibleRows,
                typing: $typing,
                input: input,
                scrollToCursor: scrollToCursor)
        } else {
            Color.clear
                .accessibilityElement()
                .accessibilityLabel("Terminal")
                .accessibilityActions {
                    terminalAccessibilityActions(
                        store: store,
                        typing: $typing,
                        input: input,
                        scrollToCursor: scrollToCursor)
                }
        }
    }
}

struct TerminalAccessibilityRows: View {
    let store: TerminalGridStore
    let cell: CGSize
    let visibleRows: Range<Int>?
    @Binding var typing: Bool
    let input: TerminalInput?
    let scrollToCursor: () -> Void

    var rowIndices: Range<Int> {
        store.drawnRows(for: visibleRows)
    }

    var spokenLines: [String] {
        rowIndices.map(store.spokenLine(at:))
    }

    var body: some View {
        let rows = rowIndices
        let trailingRows = store.rowCount - rows.upperBound
        let lineWidth = cell.width * CGFloat(store.width)
        VStack(alignment: .leading, spacing: 0) {
            if rows.lowerBound > 0 {
                Color.clear
                    .frame(width: 1, height: CGFloat(rows.lowerBound) * cell.height)
                    .accessibilityHidden(true)
            }
            ForEach(rows, id: \.self) { index in
                Text(store.spokenLine(at: index))
                    .frame(width: lineWidth, height: cell.height, alignment: .leading)
                    .accessibilityActions {
                        terminalAccessibilityActions(
                            store: store,
                            typing: $typing,
                            input: input,
                            scrollToCursor: scrollToCursor)
                    }
            }
            if trailingRows > 0 {
                Color.clear
                    .frame(width: 1, height: CGFloat(trailingRows) * cell.height)
                    .accessibilityHidden(true)
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Terminal")
    }
}
