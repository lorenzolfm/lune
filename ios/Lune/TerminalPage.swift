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

private enum SizeMode {
    case wantPhone
    case opening(SizeHold)
    case holding(SizeHold)
    case desktop, takenBack, dropped, unsupported

    var wantsPhone: Bool {
        switch self {
        case .wantPhone, .opening, .holding: true
        case .desktop, .takenBack, .dropped, .unsupported: false
        }
    }

    var isHolding: Bool { if case .holding = self { true } else { false } }

    var activeHold: SizeHold? {
        switch self {
        case .opening(let hold), .holding(let hold): hold
        case .wantPhone, .desktop, .takenBack, .dropped, .unsupported: nil
        }
    }

    var notice: String? { if case .takenBack = self { "Desktop took back control" } else { nil } }

    var toggled: SizeMode? {
        switch self {
        case .wantPhone, .opening, .holding: .desktop
        case .desktop, .takenBack, .dropped: .wantPhone
        case .unsupported: nil
        }
    }

    var retried: SizeMode {
        switch self {
        case .dropped, .unsupported: .wantPhone
        case .wantPhone, .opening, .holding, .desktop, .takenBack: self
        }
    }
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
    @State private var viewport: TerminalSize?
    @State private var sizeMode = SizeMode.wantPhone
    @State private var failed: String?

    private var isShown: Bool { if case .shown = seeing { true } else { false } }

    private var activeTerminal: (grid: TerminalGrid, view: TerminalView?)? {
        switch seeing {
        case .shown(let grid, let view): (grid, view)
        case .paused(let grid): (grid, nil)
        case .opening, .closed, .ended: nil
        }
    }

    var body: some View {
        content
            .moonlit()
            .navigationTitle(place.title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                if isShown, let next = sizeMode.toggled {
                    Button {
                        sizeMode = next
                    } label: {
                        Label(
                            sizeMode.wantsPhone ? "Desktop size" : "Fit phone",
                            systemImage: sizeMode.wantsPhone ? "desktopcomputer" : "iphone")
                    }
                }
                if let active = activeTerminal {
                    terminalControlsMenu(grid: active.grid, view: active.view)
                }
            }
            .background {
                if let active = activeTerminal {
                    terminalShortcuts(grid: active.grid, view: active.view)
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
                    if let notice = sizeMode.notice {
                        HStack {
                            Text(notice)
                                .font(.caption)
                                .foregroundStyle(Palette.mute)
                            Spacer()
                            Button("Fit phone") { sizeMode = .wantPhone }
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
                guard let updated, case .holding(let hold) = sizeMode else { return }
                resizeHold(hold, to: updated)
            }
            .task(id: Viewing(opens: opens, active: phase == .active)) { await show() }
            .task(
                id: SizeHolding(
                    opens: opens, active: phase == .active, wanted: sizeMode.wantsPhone,
                    ready: isShown && viewport != nil)
            ) { await holdSize() }
    }

    @ViewBuilder
    private var content: some View {
        switch seeing {
        case .opening:
            ProgressView("Opening the terminal")
        case .shown(let grid, let view):
            TerminalScreen(
                grid: grid, size: $size, typing: $typing, viewport: $viewport,
                holdingSize: sizeMode.isHolding, input: input(into: view))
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
                Button("Retry") {
                    sizeMode = sizeMode.retried
                    opens += 1
                }
            }
        }
    }

    private func holdSize() async {
        guard phase == .active, sizeMode.wantsPhone, isShown, let cells = viewport
        else { return }
        guard let hold = openSizeHold(cells) else { return }
        sizeMode = .opening(hold)
        defer {
            hold.release()
            if sizeMode.activeHold === hold {
                sizeMode = .wantPhone
            }
        }
        let started = await withTaskCancellationHandler {
            await hold.started()
        } onCancel: {
            hold.release()
        }
        guard !Task.isCancelled else { return }
        switch started {
        case .held:
            sizeMode = .holding(hold)
            if let latest = viewport {
                resizeHold(hold, to: latest)
            }
        case .ended(let end):
            endSizeHold(end)
            return
        }
        let end = await withTaskCancellationHandler {
            await hold.ended()
        } onCancel: {
            hold.release()
        }
        guard !Task.isCancelled else { return }
        endSizeHold(end)
    }

    private func openSizeHold(_ cells: TerminalSize) -> SizeHold? {
        do {
            return try luned.holdSize(place.terminal, size: cells)
        } catch {
            sizeMode = .dropped
            failed = reason(error)
            return nil
        }
    }

    private func resizeHold(_ hold: SizeHold, to cells: TerminalSize) {
        said {
            switch try hold.resize(size: cells) {
            case .sent, .ended:
                break
            }
        }
    }

    private func endSizeHold(_ end: HoldEnd) {
        switch end {
        case .takenBack: sizeMode = .takenBack
        case .unsupported: sizeMode = .unsupported
        case .closed: sizeMode = .dropped
        case .released: break
        case .lost(let why), .refused(let why):
            sizeMode = .dropped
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

    private func terminalControlsMenu(grid: TerminalGrid, view: TerminalView?) -> some View {
        Menu("Terminal controls", systemImage: "ellipsis.circle") {
            Section("Text Size") {
                Button("Zoom In", systemImage: "plus.magnifyingglass") {
                    zoomIn()
                }
                .disabled(size >= TerminalFont.largest)
                .keyboardShortcut("+", modifiers: .command)
                Button("Zoom Out", systemImage: "minus.magnifyingglass") {
                    zoomOut()
                }
                .disabled(size <= TerminalFont.smallest)
                .keyboardShortcut("-", modifiers: .command)
                Button("Reset Zoom", systemImage: "arrow.counterclockwise") {
                    resetZoom()
                }
                .disabled(abs(size - TerminalFont.readable) < 0.01)
                .keyboardShortcut("0", modifiers: .command)
            }
            Section("Scrollback") {
                Button("Page Up", systemImage: "chevron.up") {
                    pageUp(grid, in: view)
                }
                .disabled(view == nil || grid.scrolledBack >= grid.scrollback)
                .keyboardShortcut(.pageUp, modifiers: .command)
                Button("Page Down", systemImage: "chevron.down") {
                    pageDown(grid, in: view)
                }
                .disabled(view == nil || grid.scrolledBack == 0)
                .keyboardShortcut(.pageDown, modifiers: .command)
                Button("Jump to Live", systemImage: "arrow.down.to.line") {
                    jumpToLive(grid, in: view)
                }
                .disabled(view == nil || grid.scrolledBack == 0)
                .keyboardShortcut(.end, modifiers: .command)
            }
        }
    }

    private func terminalShortcuts(grid: TerminalGrid, view: TerminalView?) -> some View {
        VStack(spacing: 0) {
            Button("Zoom In") { zoomIn() }
                .disabled(size >= TerminalFont.largest)
                .keyboardShortcut("+", modifiers: .command)
            Button("Zoom In") { zoomIn() }
                .disabled(size >= TerminalFont.largest)
                .keyboardShortcut("=", modifiers: .command)
            Button("Zoom Out") { zoomOut() }
                .disabled(size <= TerminalFont.smallest)
                .keyboardShortcut("-", modifiers: .command)
            Button("Reset Zoom") { resetZoom() }
                .disabled(abs(size - TerminalFont.readable) < 0.01)
                .keyboardShortcut("0", modifiers: .command)
            Button("Page Up") { pageUp(grid, in: view) }
                .disabled(view == nil || grid.scrolledBack >= grid.scrollback)
                .keyboardShortcut(.pageUp, modifiers: .command)
            Button("Page Down") { pageDown(grid, in: view) }
                .disabled(view == nil || grid.scrolledBack == 0)
                .keyboardShortcut(.pageDown, modifiers: .command)
            Button("Jump to Live") { jumpToLive(grid, in: view) }
                .disabled(view == nil || grid.scrolledBack == 0)
                .keyboardShortcut(.end, modifiers: .command)
        }
        .frame(width: 0, height: 0)
        .opacity(0)
        .allowsHitTesting(false)
        .accessibilityHidden(true)
    }

    private func zoomIn() {
        size = TerminalFont.zoomedIn(from: size)
    }

    private func zoomOut() {
        size = TerminalFont.zoomedOut(from: size)
    }

    private func resetZoom() {
        size = TerminalFont.readable
    }

    private func pageUp(_ grid: TerminalGrid, in view: TerminalView?) {
        guard let view, grid.scrolledBack < grid.scrollback else { return }
        said { try view.scroll(back: grid.halfPage) }
    }

    private func pageDown(_ grid: TerminalGrid, in view: TerminalView?) {
        guard let view, grid.scrolledBack > 0 else { return }
        said { try view.scroll(back: -grid.halfPage) }
    }

    private func jumpToLive(_ grid: TerminalGrid, in view: TerminalView?) {
        guard let view, grid.scrolledBack > 0 else { return }
        said { try view.scroll(back: -Int32(clamping: grid.scrolledBack)) }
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
