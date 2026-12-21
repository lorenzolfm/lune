import LunePhone
import SwiftUI
import UIKit

struct TerminalPlace: Hashable {
    let terminal: TerminalKey
    let title: String
}

enum Seeing {
    case opening
    case shown(TerminalGrid, through: TerminalView)
    case paused(TerminalGrid)
    case reopening(TerminalGrid)
    case closed
    case ended(String, last: TerminalGrid?)

    var grid: TerminalGrid? {
        switch self {
        case .shown(let grid, _), .paused(let grid), .reopening(let grid): grid
        case .ended(_, let last): last
        case .opening, .closed: nil
        }
    }

    var awaitsFrames: Bool {
        switch self {
        case .opening, .paused, .reopening, .ended: true
        case .shown, .closed: false
        }
    }

    var resumed: Seeing {
        switch self {
        case .paused(let grid): .reopening(grid)
        case .opening, .shown, .reopening, .closed, .ended: self
        }
    }

    func status(failed: String?) -> Spoken? {
        switch self {
        case .ended(let why, _): Spoken("Disconnected: \(why)", .high)
        case .reopening: Spoken("Reconnecting to the terminal")
        case .closed: Spoken("The terminal closed")
        case .opening, .shown, .paused: failed.map(Spoken.error)
        }
    }

    mutating func apply(_ delta: GridDelta, from view: TerminalView) {
        guard case .shown(var grid, let shownBy) = self, shownBy === view else {
            preconditionFailure("terminal delta arrived before a shown grid from this view")
        }
        grid.apply(delta)
        self = .shown(grid, through: view)
    }
}

private struct Viewing: Equatable {
    let opens: UInt64
    let active: Bool
}

enum SizeMode {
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

    var dismissed: SizeMode {
        switch self {
        case .takenBack: .desktop
        case .wantPhone, .opening, .holding, .desktop, .dropped, .unsupported: self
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

    var body: some View {
        TerminalContent(terminal: place.terminal, isActive: true)
            .navigationTitle(place.title)
            .navigationBarTitleDisplayMode(.inline)
            .onAppear { luned.saw(place.terminal) }
            .onDisappear { luned.saw(place.terminal) }
    }
}

struct TerminalContent: View {
    let terminal: TerminalKey
    let isActive: Bool
    @Environment(Luned.self) private var luned
    @Environment(\.scenePhase) private var phase
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize
    @State private var seeing = Seeing.opening
    @State private var opens: UInt64 = 0
    @State private var typing = false
    @State private var ctrl = false
    @State private var keystrokes: UInt64 = 0
    @State private var textSize = TerminalTextSize.automatic
    @State private var viewport: TerminalSize?
    @State private var sizeMode = SizeMode.wantPhone
    @State private var failed: String?

    private var isShown: Bool { if case .shown = seeing { true } else { false } }

    private var font: TerminalFont {
        TerminalFont(dynamicTypeSize: dynamicTypeSize)
    }

    var body: some View {
        content
            .moonlit()
            .toolbar {
                if isActive, isShown, let next = sizeMode.toggled {
                    Button {
                        sizeMode = next
                    } label: {
                        Label(
                            sizeMode.wantsPhone ? "Desktop size" : "Fit phone",
                            systemImage: sizeMode.wantsPhone ? "desktopcomputer" : "iphone")
                    }
                }
            }
            .safeAreaInset(edge: .top) { topBanner }
            .announce(isActive ? status : nil)
            .announce(isActive ? sizeMode.notice.map { Spoken($0) } : nil)
            .safeAreaInset(edge: .bottom) {
                if case .shown(_, let view) = seeing {
                    KeyBar(
                        ctrl: $ctrl, typing: $typing,
                        press: { press($0, into: view) },
                        type: { type($0, into: view) })
                }
            }
            .onChange(of: isActive) { _, active in
                if !active {
                    typing = false
                    ctrl = false
                }
            }
            .onChange(of: phase) { _, now in
                if now != .active { forgetHiddenViewport() }
            }
            .onDisappear { forgetHiddenViewport() }
            .onChange(of: viewport) { _, updated in
                guard let updated, case .holding(let hold) = sizeMode else { return }
                resizeHold(hold, to: updated)
            }
            .onChange(of: luned.reachedRoute(to: terminal)) { _, route in
                if route != nil, phase == .active, seeing.awaitsFrames {
                    retry()
                }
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
            LabeledProgressView("Opening the terminal")
        case .shown(let grid, let view):
            TerminalScreen(
                grid: grid, font: font, textSize: $textSize,
                typing: $typing, viewport: $viewport,
                holdingSize: sizeMode.isHolding, isActive: isActive, input: input(into: view))
        case .paused(let grid), .reopening(let grid), .ended(_, let grid?):
            TerminalScreen(
                grid: grid, font: font, textSize: $textSize,
                typing: $typing, viewport: $viewport,
                holdingSize: false, isActive: isActive, input: nil)
        case .closed:
            ContentUnavailableView(
                "The terminal closed", systemImage: "terminal",
                description: Text("Its program ended, or the desktop closed it."))
        case .ended(let why, nil):
            ContentUnavailableView {
                Label("The terminal is not shown", systemImage: "terminal")
            } description: {
                Text(why)
            } actions: {
                Button("Retry", action: retry)
            }
        }
    }

    private var status: Spoken? {
        seeing.status(failed: failed)
    }

    @ViewBuilder
    private var topBanner: some View {
        VStack(spacing: 0) {
            switch seeing {
            case .ended(let why, .some):
                ReconnectNotice(why, retry: retry)
            case .reopening:
                ReopeningNotice()
            case .opening, .shown, .paused, .closed, .ended(_, nil):
                if let failed {
                    ErrorBanner(failed) { self.failed = nil }
                }
            }
            if let notice = sizeMode.notice {
                SizeNotice(
                    notice,
                    fitPhone: { sizeMode = .wantPhone },
                    dismiss: { sizeMode = sizeMode.dismissed })
            }
        }
    }
}

extension TerminalContent {
    private func retry() {
        seeing = seeing.grid.map(Seeing.reopening) ?? .opening
        sizeMode = sizeMode.retried
        opens += 1
    }

    private func forgetHiddenViewport() {
        if !isActive { viewport = nil }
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
            return try luned.holdSize(terminal, size: cells)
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
            view = try luned.terminal(terminal)
        } catch {
            seeing = .ended(reason(error), last: seeing.grid)
            return
        }
        failed = nil
        seeing = seeing.resumed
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
            case .shown(let grid): seeing = .shown(grid, through: view)
            case .changed(let delta): seeing.apply(delta, from: view)
            case .closed:
                seeing = .closed
                return
            case .lost(let why), .refused(let why):
                seeing = .ended(why, last: seeing.grid)
                return
            }
        }
    }

    private func input(into view: TerminalView) -> TerminalInput {
        TerminalInput(
            typed: { type($0, into: view) },
            pasted: { paste(into: view) },
            deleted: { press(.backspace, into: view) },
            scroll: { back in said { try view.scroll(back: back) } },
            keystrokes: keystrokes)
    }

    private func type(_ text: String, into view: TerminalView) {
        send { try view.typed(text: text, ctrl: ctrl) }
    }

    private func paste(into view: TerminalView) {
        let text = UIPasteboard.general.string ?? ""
        if said({ try view.pasted(text: text) }) {
            keystrokes &+= 1
        }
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
