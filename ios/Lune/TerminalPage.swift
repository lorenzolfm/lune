import LunePhone
import SwiftUI
import UIKit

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
    @State private var autoRetry = TerminalAutoRetry()
    @State private var manualRetry = TerminalManualRetry()
    @State private var retryTask: Task<Void, Never>?
    @State private var activeShow: UUID?
    @State private var typing = false
    @State private var ctrl = false
    @State private var keystrokes: UInt64 = 0
    @State private var textSize = TerminalTextSize.automatic
    @State private var viewport: TerminalSize?
    @State private var sizeMode = SizeMode.wantPhone
    @State private var failed: String?
    @State private var pendingInput: UInt32 = 0
    @State private var surface = UUID()

    private var isShown: Bool { if case .shown = seeing { true } else { false } }

    private var lifecycle: TerminalLifecycle {
        TerminalLifecycle(isActive: isActive, isSceneActive: phase == .active, opens: opens)
    }

    private var sizeHolding: TerminalRun {
        lifecycle.sizeHolding(
            sizeMode: sizeMode, isShown: isShown, hasViewport: viewport != nil)
    }

    private var retryRun: TerminalRetryRun {
        autoRetry.run(
            viewing: lifecycle.viewing,
            seeing: seeing,
            isShowing: activeShow != nil,
            hasRoute: luned.reachedRoute(to: terminal) != nil)
    }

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
            .safeAreaInset(edge: .top) {
                TerminalTopBanner(
                    seeing: seeing, failed: failed, pendingInput: pendingInput,
                    sizeMode: sizeMode, retry: retry, dismissFailed: { failed = nil },
                    fitPhone: { sizeMode = .wantPhone },
                    dismissSizeNotice: { sizeMode = sizeMode.dismissed })
            }
            .announce(isActive ? status : nil, isActive: isActive, surface: surface)
            .announce(
                isActive ? sizeMode.notice.map { Spoken($0) } : nil,
                isActive: isActive,
                surface: surface
            )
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
                    cancelRetry()
                }
            }
            .onChange(of: phase) { _, now in
                if now == .active {
                    autoRetry.reset()
                } else {
                    forgetHiddenViewport()
                    cancelRetry()
                }
            }
            .onDisappear {
                forgetHiddenViewport()
                cancelRetry()
            }
            .onChange(of: viewport) { _, updated in
                guard let updated, case .holding(let hold) = sizeMode else { return }
                resizeHold(hold, to: updated)
            }
            .onChange(of: luned.reachedRoute(to: terminal)) { _, route in
                if let route {
                    autoRetry.reset()
                    if manualRetry.shouldReopenForRoute(
                        route, seeing: seeing, isSceneActive: phase == .active)
                    {
                        reopen()
                    }
                } else {
                    manualRetry.noteRouteLost()
                }
            }
            .task(id: lifecycle.viewing) { await show() }
            .task(id: sizeHolding) { await holdSize() }
            .task(id: retryRun) { await retryEnded(retryRun) }
    }

    @ViewBuilder
    private var content: some View {
        switch seeing {
        case .opening:
            LabeledProgressView("Opening the terminal")
        case .shown(let store, let view):
            TerminalScreen(
                store: store, font: font, textSize: $textSize,
                typing: $typing, viewport: $viewport,
                holdingSize: sizeMode.isHolding, isActive: isActive, input: input(into: view),
                surface: surface)
        case .paused(let store), .reopening(let store), .ended(_, let store?):
            TerminalScreen(
                store: store, font: font, textSize: $textSize,
                typing: $typing, viewport: $viewport,
                holdingSize: false, isActive: isActive, input: nil,
                surface: surface)
        case .closed:
            TerminalClosedView()
        case .ended(let why, nil):
            TerminalUnavailableView(reason: why, retry: retry)
        }
    }

    private var status: Spoken? {
        seeing.status(failed: failed)
    }
}

extension TerminalContent {
    private func retry() {
        guard let attempt = manualRetry.begin(seeing: seeing) else { return }
        autoRetry.reset()
        seeing = seeing.retrying
        sizeMode = sizeMode.retried
        let host = luned.watchedHost(for: terminal)
        retryTask = Task { await finishRetry(attempt: attempt, host: host) }
    }

    private func finishRetry(attempt: UInt64, host: String?) async {
        if let host {
            _ = await luned.refreshHost(via: host)
        } else {
            await luned.refresh()
            guard !Task.isCancelled else { return }
            await luned.waitForGather()
        }
        guard !Task.isCancelled else { return }
        let shouldReopen = manualRetry.finish(
            attempt: attempt,
            isViewing: isActive && phase == .active,
            seeing: seeing,
            reachedRoute: luned.reachedRoute(to: terminal))
        if !manualRetry.isRefreshing { retryTask = nil }
        if shouldReopen { reopen() }
    }

    private func cancelRetry() {
        retryTask?.cancel()
        retryTask = nil
        manualRetry.cancel()
    }

    private func reopen() {
        if case .closed = seeing {
            preconditionFailure("cannot reopen a closed terminal")
        }
        seeing = seeing.retrying
        sizeMode = sizeMode.retried
        opens += 1
    }

    private func retryEnded(_ scheduled: TerminalRetryRun) async {
        guard case .scheduled(_, _, let delay) = scheduled else { return }
        do {
            try await Task.sleep(for: delay)
        } catch {
            return
        }
        guard !Task.isCancelled, retryRun == scheduled else { return }
        let recorded = autoRetry.recordAttempt()
        assert(recorded, "a scheduled retry must have remaining attempts")
        guard recorded else { return }
        reopen()
    }

    private func forgetHiddenViewport() {
        if !isActive { viewport = nil }
    }

    private func holdSize() async {
        guard case .running = sizeHolding, let cells = viewport else { return }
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
        let outcome = sizeMode.ended(end)
        sizeMode = outcome.mode
        if let failure = outcome.failure { failed = failure }
    }

    private func show() async {
        guard case .running = lifecycle.viewing else { return }
        if case .closed = seeing { return }
        let attempt = UUID()
        activeShow = attempt
        defer {
            if activeShow == attempt {
                activeShow = nil
            }
        }
        let view: TerminalView
        do {
            view = try luned.terminal(terminal)
        } catch {
            seeing = .ended(reason(error), last: seeing.store)
            return
        }
        failed = nil
        pendingInput = 0
        seeing = seeing.resumed
        defer {
            view.close()
            pendingInput = 0
            if case .shown(let store, let shownBy) = seeing, shownBy === view {
                seeing = .paused(store)
            }
        }
        while !Task.isCancelled {
            let framed = await withTaskCancellationHandler {
                await view.next()
            } onCancel: {
                view.close()
            }
            guard !Task.isCancelled else { return }
            if !handle(framed, from: view) {
                return
            }
        }
    }

    private func handle(_ framed: Framed, from view: TerminalView) -> Bool {
        switch framed {
        case .shown(let grid):
            applyShown(grid, through: view)
            return true
        case .changed(let delta):
            seeing.apply(delta, from: view)
            return true
        case .pending(let count):
            pendingInput = count
            return true
        case .closed:
            pendingInput = 0
            seeing = .closed
            return false
        case .lost(let why), .refused(let why):
            pendingInput = 0
            seeing = .ended(why, last: seeing.store)
            return false
        }
    }

    private func applyShown(_ grid: TerminalGrid, through view: TerminalView) {
        if let next = seeing.shown(grid, through: view) {
            seeing = next
            autoRetry.reset()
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
