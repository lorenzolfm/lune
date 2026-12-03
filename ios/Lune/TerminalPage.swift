import LunePhone
import SwiftUI

struct TerminalPlace: Hashable {
    let terminal: TerminalKey
    let title: String
}

private enum Seeing {
    case opening
    case shown(TerminalGrid, through: TerminalView)
    case paused(TerminalGrid)
    case closed
    case ended(String)
}

private struct Viewing: Equatable {
    let opens: UInt64
    let active: Bool
}

private struct SizeHolding: Equatable {
    let opens: UInt64
    let active: Bool
    let wanted: Bool
    let ready: Bool
}

struct TerminalPage: View {
    let place: TerminalPlace
    @Environment(Luned.self) private var luned
    @Environment(\.scenePhase) private var phase
    @State private var seeing = Seeing.opening
    @State private var opens: UInt64 = 0
    @State private var typing = false
    @State private var ctrl = false
    @State private var keystrokes: UInt64 = 0
    @State private var size = TerminalFont.readable
    @State private var viewport: CellSize?
    @State private var wantPhoneSize = true
    @State private var sizeUnsupported = false
    @State private var sizeHold: SizeHold?
    @State private var sizeNotice: String?
    @State private var failed: String?

    private var isShown: Bool {
        if case .shown = seeing {
            return true
        }
        return false
    }

    var body: some View {
        content
            .moonlit()
            .navigationTitle(place.title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                if !sizeUnsupported, isShown {
                    Button {
                        sizeNotice = nil
                        wantPhoneSize.toggle()
                    } label: {
                        Label(
                            wantPhoneSize ? "Desktop size" : "Fit phone",
                            systemImage: wantPhoneSize ? "desktopcomputer" : "iphone")
                    }
                }
            }
            .safeAreaInset(edge: .top) {
                VStack(spacing: 0) {
                    if let failed {
                        Label(failed, systemImage: "exclamationmark.triangle")
                            .font(.caption)
                            .foregroundStyle(Palette.red)
                            .padding(.horizontal)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(Palette.surface)
                    }
                    if let sizeNotice {
                        HStack {
                            Text(sizeNotice)
                                .font(.caption)
                                .foregroundStyle(Palette.mute)
                            Spacer()
                            Button("Fit phone") {
                                sizeNotice = nil
                                wantPhoneSize = true
                            }
                            .font(.caption.bold())
                        }
                        .padding(.horizontal)
                        .padding(.vertical, 6)
                        .background(Palette.surface)
                    }
                }
            }
            .safeAreaInset(edge: .bottom) {
                if case .shown(_, let view) = seeing {
                    KeyBar(
                        ctrl: $ctrl, typing: $typing,
                        press: { press($0, into: view) },
                        type: { type($0, into: view) })
                }
            }
            .onAppear { luned.saw(place.terminal) }
            .onDisappear { luned.saw(place.terminal) }
            .onChange(of: viewport) { _, updated in
                guard let updated, let hold = sizeHold else { return }
                said { try hold.resize(columns: updated.columns, rows: updated.rows) }
            }
            .task(id: Viewing(opens: opens, active: phase == .active)) {
                await show()
            }
            .task(
                id: SizeHolding(
                    opens: opens,
                    active: phase == .active,
                    wanted: wantPhoneSize,
                    ready: isShown && viewport != nil)
            ) {
                await holdSize()
            }
    }

    @ViewBuilder
    private var content: some View {
        switch seeing {
        case .opening:
            ProgressView("Opening the terminal")
        case .shown(let grid, let view):
            TerminalScreen(
                grid: grid, size: $size, typing: $typing, viewport: $viewport,
                holdingSize: sizeHold != nil, input: input(into: view))
        case .paused(let grid):
            TerminalScreen(
                grid: grid, size: $size, typing: $typing, viewport: $viewport,
                holdingSize: false, input: nil)
        case .closed:
            ContentUnavailableView(
                "The terminal closed", systemImage: "terminal",
                description: Text("Its program ended, or the desktop closed it."))
        case .ended(let why):
            ContentUnavailableView {
                Label("The terminal is not shown", systemImage: "terminal")
            } description: {
                Text(why)
            } actions: {
                Button("Retry") { opens += 1 }
            }
        }
    }

    private static let sizeHoldEventsMax = 2

    private func holdSize() async {
        guard phase == .active, wantPhoneSize, !sizeUnsupported, isShown, let cells = viewport
        else { return }
        guard let hold = openSizeHold(cells) else { return }
        sizeHold = hold
        sizeNotice = nil
        defer {
            hold.release()
            if sizeHold === hold {
                sizeHold = nil
            }
        }
        for _ in 0..<TerminalPage.sizeHoldEventsMax {
            guard !Task.isCancelled else { return }
            let event = await withTaskCancellationHandler {
                await hold.next()
            } onCancel: {
                hold.release()
            }
            guard !Task.isCancelled else { return }
            if case .held = event {
                if let latest = viewport {
                    said { try hold.resize(columns: latest.columns, rows: latest.rows) }
                }
                continue
            }
            endSizeHold(event)
            return
        }
        preconditionFailure("SizeHold emitted more than \(TerminalPage.sizeHoldEventsMax) events")
    }

    private func openSizeHold(_ cells: CellSize) -> SizeHold? {
        do {
            return try luned.holdSize(
                place.terminal, columns: cells.columns, rows: cells.rows)
        } catch {
            wantPhoneSize = false
            failed = reason(error)
            return nil
        }
    }

    private func endSizeHold(_ event: SizeEvent) {
        switch event {
        case .held:
            preconditionFailure("endSizeHold handles only terminal SizeEvents")
        case .takenBack:
            wantPhoneSize = false
            sizeNotice = "Desktop took back control"
        case .unsupported:
            sizeUnsupported = true
            wantPhoneSize = false
        case .closed:
            break
        case .lost(let why), .refused(let why):
            wantPhoneSize = false
            failed = why
        }
    }

    private func show() async {
        guard phase == .active else { return }
        if case .closed = seeing { return }
        let view: TerminalView
        do {
            view = try luned.terminal(place.terminal)
        } catch {
            seeing = .ended(reason(error))
            return
        }
        failed = nil
        defer {
            view.close()
            if case .shown(let grid, let shownBy) = seeing, shownBy === view {
                seeing = .paused(grid)
            }
        }
        while !Task.isCancelled {
            let framed = await withTaskCancellationHandler {
                await view.next()
            } onCancel: {
                view.close()
            }
            guard !Task.isCancelled else { return }
            switch framed {
            case .shown(let grid):
                seeing = .shown(grid, through: view)
            case .closed:
                seeing = .closed
                return
            case .lost(let why), .refused(let why):
                seeing = .ended(why)
                return
            }
        }
    }

    private func input(into view: TerminalView) -> TerminalInput {
        TerminalInput(
            typed: { type($0, into: view) },
            deleted: { press(.backspace, into: view) },
            scroll: { back in said { try view.scroll(back: back) } },
            keystrokes: keystrokes)
    }

    private func type(_ text: String, into view: TerminalView) {
        send { try view.typed(text: text, ctrl: ctrl) }
    }

    private func press(_ key: KeyName, into view: TerminalView) {
        send { try view.pressed(key: key, ctrl: ctrl) }
    }

    private func send(_ saying: () throws -> Void) {
        if said(saying) {
            ctrl = false
            keystrokes &+= 1
        }
    }

    @discardableResult
    private func said(_ saying: () throws -> Void) -> Bool {
        do {
            try saying()
            failed = nil
            return true
        } catch {
            failed = reason(error)
            return false
        }
    }
}

private struct KeyBar: View {
    @Binding var ctrl: Bool
    @Binding var typing: Bool
    let press: (KeyName) -> Void
    let type: (String) -> Void

    private static let symbols = ["/", "-", "|", "~"]
    private static let keyHeight: CGFloat = 36
    private static let keyWidthMin: CGFloat = 40
    private static let keyPadding: CGFloat = 10
    private static let keyboardWidthMin: CGFloat = 48
    private static let dividerHeight = keyHeight * 0.6

    var body: some View {
        HStack(spacing: 0) {
            ScrollView(.horizontal) {
                HStack(spacing: 0) {
                    key("esc") { press(.escape) }
                    key("tab") { press(.tab) }
                    Button {
                        ctrl.toggle()
                    } label: {
                        keyFace("ctrl")
                            .foregroundStyle(ctrl ? Palette.ink : Palette.accent)
                            .background(
                                ctrl ? Palette.accent : .clear,
                                in: RoundedRectangle(cornerRadius: 8))
                    }
                    .accessibilityAddTraits(ctrl ? .isSelected : [])
                    arrow("Left", "arrow.left", .left)
                    arrow("Up", "arrow.up", .up)
                    arrow("Down", "arrow.down", .down)
                    arrow("Right", "arrow.right", .right)
                    ForEach(KeyBar.symbols, id: \.self) { symbol in
                        key(symbol) { type(symbol) }
                    }
                }
                .padding(.horizontal, 4)
            }
            .scrollIndicators(.hidden)
            Divider()
                .frame(height: KeyBar.dividerHeight)
            Button(
                typing ? "Hide the keyboard" : "Show the keyboard",
                systemImage: typing ? "keyboard.chevron.compact.down" : "keyboard"
            ) {
                typing.toggle()
            }
            .labelStyle(.iconOnly)
            .frame(minWidth: KeyBar.keyboardWidthMin, minHeight: KeyBar.keyHeight)
        }
        .buttonStyle(.borderless)
        .font(.system(.body, design: .monospaced))
        .dynamicTypeSize(...DynamicTypeSize.xLarge)
        .padding(.vertical, 4)
        .background(Palette.surface)
    }

    private func key(_ label: String, action: @escaping () -> Void) -> some View {
        Button(action: action) { keyFace(label) }
    }

    private func arrow(_ label: String, _ systemImage: String, _ key: KeyName) -> some View {
        Button(label, systemImage: systemImage) { press(key) }
            .labelStyle(.iconOnly)
            .frame(minWidth: KeyBar.keyWidthMin, minHeight: KeyBar.keyHeight)
    }

    private func keyFace(_ label: String) -> some View {
        Text(label)
            .fixedSize()
            .padding(.horizontal, KeyBar.keyPadding)
            .frame(minWidth: KeyBar.keyWidthMin, minHeight: KeyBar.keyHeight)
    }
}
