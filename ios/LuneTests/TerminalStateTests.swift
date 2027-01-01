import Accessibility
import LunePhone
import Testing

@testable import Lune

private func sampleGrid() -> TerminalGrid {
    TerminalGrid(
        width: 80, rows: [Row(runs: [], text: "prompt")], cursor: nil, scrolledBack: 0,
        scrollback: 0, foreground: Rgb(red: 255, green: 255, blue: 255),
        background: Rgb(red: 0, green: 0, blue: 0))
}

@MainActor
struct TerminalStateTests {
    @Test func pausedTransitionsToReopeningOnResumeAndAnnouncesReconnecting() {
        let store = TerminalGridStore(sampleGrid())
        let paused = Seeing.paused(store)
        #expect(paused.status(failed: nil) == nil)
        #expect(paused.status(failed: "network lost") == .error("network lost"))

        let resumed = paused.resumed
        guard case .reopening(let reopened) = resumed else {
            Issue.record("expected paused to transition to reopening on resume")
            return
        }
        #expect(reopened === store)
        #expect(resumed.status(failed: nil) == Spoken("Reconnecting to the terminal"))
        #expect(resumed.status(failed: "ignored") == Spoken("Reconnecting to the terminal"))
    }

    @Test func closedNeverEntersReopeningOnResume() {
        let closed = Seeing.closed.resumed
        guard case .closed = closed else {
            Issue.record("expected closed to remain closed on resume")
            return
        }
        #expect(closed.status(failed: nil) == Spoken("The terminal closed"))
    }

    @Test func endedNeverEntersReopeningOnResume() {
        let store = TerminalGridStore(sampleGrid())

        let endedWithGrid = Seeing.ended("timeout", last: store).resumed
        guard case .ended(let whyWithGrid, let lastWithGrid) = endedWithGrid else {
            Issue.record("expected ended with grid to remain ended on resume")
            return
        }
        #expect(whyWithGrid == "timeout")
        #expect(lastWithGrid === store)
        #expect(endedWithGrid.status(failed: nil) == Spoken("Disconnected: timeout", .high))

        let endedWithoutGrid = Seeing.ended("refused", last: nil).resumed
        guard case .ended(let whyWithoutGrid, let lastWithoutGrid) = endedWithoutGrid else {
            Issue.record("expected ended without grid to remain ended on resume")
            return
        }
        #expect(whyWithoutGrid == "refused")
        #expect(lastWithoutGrid == nil)
        #expect(endedWithoutGrid.status(failed: nil) == Spoken("Disconnected: refused", .high))
    }

    @Test func openingAndReopeningStayUnchangedOnResume() {
        let store = TerminalGridStore(sampleGrid())

        guard case .opening = Seeing.opening.resumed else {
            Issue.record("expected opening to remain opening on resume")
            return
        }
        #expect(Seeing.opening.status(failed: nil) == nil)

        guard case .reopening(let reopened) = Seeing.reopening(store).resumed else {
            Issue.record("expected reopening to remain reopening on resume")
            return
        }
        #expect(reopened === store)
    }

    @Test func dismissingTakenBackSwitchesToDesktopAndKeepsFitPhoneAvailable() {
        let takenBack = SizeMode.takenBack
        #expect(takenBack.notice == "Desktop took back control")
        #expect(!takenBack.wantsPhone)

        let dismissed = takenBack.dismissed
        guard case .desktop = dismissed else {
            Issue.record("expected takenBack dismissal to transition to desktop")
            return
        }
        #expect(dismissed.notice == nil)
        #expect(!dismissed.wantsPhone)
        guard case .wantPhone = dismissed.toggled else {
            Issue.record("expected desktop toggled mode to remain wantPhone")
            return
        }
    }

    @Test func dismissingNonTakenBackSizeModesLeavesThemUnchanged() {
        guard case .wantPhone = SizeMode.wantPhone.dismissed else {
            Issue.record("expected wantPhone to remain unchanged on dismiss")
            return
        }
        guard case .desktop = SizeMode.desktop.dismissed else {
            Issue.record("expected desktop to remain unchanged on dismiss")
            return
        }
        guard case .dropped = SizeMode.dropped.dismissed else {
            Issue.record("expected dropped to remain unchanged on dismiss")
            return
        }
        guard case .unsupported = SizeMode.unsupported.dismissed else {
            Issue.record("expected unsupported to remain unchanged on dismiss")
            return
        }
    }

    @Test func onlyTheActiveTabOfAForegroundSceneStreamsAndHoldsTheSize() {
        for isActive in [true, false] {
            for isSceneActive in [true, false] {
                let lifecycle = TerminalLifecycle(
                    isActive: isActive, isSceneActive: isSceneActive, opens: 1)
                let expected: TerminalRun =
                    isActive && isSceneActive ? .running(opens: 1) : .idle
                #expect(lifecycle.viewing == expected)
                #expect(
                    lifecycle.sizeHolding(sizeMode: .wantPhone, isShown: true, hasViewport: true)
                        == expected)
            }
        }
    }

    @Test func theSizeIsHeldOnlyForAShownTerminalThatWantsThePhone() {
        let active = TerminalLifecycle(isActive: true, isSceneActive: true, opens: 2)
        #expect(
            active.sizeHolding(sizeMode: .wantPhone, isShown: true, hasViewport: true)
                == .running(opens: 2))
        #expect(
            active.sizeHolding(sizeMode: .wantPhone, isShown: false, hasViewport: true) == .idle)
        #expect(
            active.sizeHolding(sizeMode: .wantPhone, isShown: true, hasViewport: false) == .idle)
        for unwanted in [SizeMode.desktop, .takenBack, .dropped, .unsupported] {
            #expect(
                active.sizeHolding(sizeMode: unwanted, isShown: true, hasViewport: true) == .idle)
        }
    }

    @Test func aRetryRestartsAnActiveTerminalAndLeavesAHiddenOneIdle() {
        func viewing(isActive: Bool, opens: UInt64) -> TerminalRun {
            TerminalLifecycle(isActive: isActive, isSceneActive: true, opens: opens).viewing
        }
        #expect(viewing(isActive: true, opens: 1) != viewing(isActive: true, opens: 2))
        #expect(viewing(isActive: false, opens: 1) == viewing(isActive: false, opens: 2))
    }

    @Test func applyingUnscrolledDeltaReplacesOnlyChangedRows() {
        var grid = gridWithRows(["a", "b", "c", "d"])
        let cursor = TerminalCursor(row: 1, column: 2, shape: .block)
        grid.apply(
            GridDelta(
                scroll: nil,
                rows: [ChangedRow(index: 1, row: Row(runs: [], text: "B"))],
                cursor: cursor,
                scrolledBack: 1,
                scrollback: 10))
        #expect(grid.rows.map(\.text) == ["a", "B", "c", "d"])
        #expect(grid.cursor == cursor)
        #expect(grid.scrolledBack == 1)
        #expect(grid.scrollback == 10)
    }

    @Test func applyingUpwardScrollDeltaShiftsRowsUpAndWritesRevealedRows() {
        var grid = gridWithRows(["a", "b", "c", "d"])
        grid.apply(
            GridDelta(
                scroll: .up(rows: 1),
                rows: [ChangedRow(index: 3, row: Row(runs: [], text: "e"))],
                cursor: nil,
                scrolledBack: 0,
                scrollback: 12))
        #expect(grid.rows.map(\.text) == ["b", "c", "d", "e"])
        #expect(grid.scrolledBack == 0)
        #expect(grid.scrollback == 12)
    }

    @Test func applyingDownwardScrollDeltaShiftsRowsDownAndWritesRevealedRows() {
        var grid = gridWithRows(["b", "c", "d", "e"])
        grid.apply(
            GridDelta(
                scroll: .down(rows: 2),
                rows: [
                    ChangedRow(index: 0, row: Row(runs: [], text: "x")),
                    ChangedRow(index: 1, row: Row(runs: [], text: "y")),
                ],
                cursor: nil,
                scrolledBack: 2,
                scrollback: 12))
        #expect(grid.rows.map(\.text) == ["x", "y", "b", "c"])
        #expect(grid.scrolledBack == 2)
        #expect(grid.scrollback == 12)
    }

    @Test func applyingCoalescedScrollDeltasUpdatesSurvivingAndRevealedRows() {
        var grid = gridWithRows(["a", "b", "c", "d"])
        grid.apply(
            GridDelta(
                scroll: .up(rows: 1),
                rows: [
                    ChangedRow(index: 0, row: Row(runs: [], text: "B")),
                    ChangedRow(index: 3, row: Row(runs: [], text: "e")),
                ],
                cursor: nil,
                scrolledBack: 0,
                scrollback: 20))
        #expect(grid.rows.map(\.text) == ["B", "c", "d", "e"])

        grid.apply(
            GridDelta(
                scroll: nil,
                rows: [
                    ChangedRow(index: 0, row: Row(runs: [], text: "p")),
                    ChangedRow(index: 1, row: Row(runs: [], text: "q")),
                ],
                cursor: nil,
                scrolledBack: 0,
                scrollback: 20))
        #expect(grid.rows.map(\.text) == ["p", "q", "d", "e"])
    }
}

extension TerminalStateTests {
    @Test func autoRetryRetriesEndedTerminalDuringFastDaemonRestartAndStopsAtBound() {
        var retry = TerminalAutoRetry()
        let ended = Seeing.ended("connection reset", last: TerminalGridStore(sampleGrid()))

        for (index, delay) in TerminalAutoRetry.defaultDelays.enumerated() {
            let opens = UInt64(index + 1)
            let viewing = TerminalLifecycle(
                isActive: true, isSceneActive: true, opens: opens
            ).viewing
            #expect(retry.canRetry)
            #expect(
                retry.run(viewing: viewing, seeing: ended, isShowing: false, hasRoute: true)
                    == .scheduled(attempt: index, opens: opens, delay: delay))
            #expect(retry.recordAttempt())
        }

        #expect(retry.attempts == retry.maxAttempts)
        #expect(!retry.canRetry)
        #expect(
            retry.run(
                viewing: .running(opens: 99), seeing: ended, isShowing: false, hasRoute: true)
                == .idle)
        #expect(!retry.recordAttempt())
    }

    @Test func autoRetryResumesAfterResetAndRespectsActivityRouteAndInFlightShow() {
        var retry = TerminalAutoRetry()
        let ended = Seeing.ended("timeout", last: nil)
        for _ in 0..<retry.maxAttempts {
            #expect(retry.recordAttempt())
        }
        #expect(!retry.canRetry)
        #expect(
            retry.run(viewing: .idle, seeing: ended, isShowing: false, hasRoute: true) == .idle)

        retry.reset()
        #expect(retry.attempts == 0)
        #expect(retry.canRetry)
        let inactive = TerminalLifecycle(isActive: false, isSceneActive: true, opens: 1).viewing
        let background = TerminalLifecycle(isActive: true, isSceneActive: false, opens: 1).viewing
        let active = TerminalLifecycle(isActive: true, isSceneActive: true, opens: 1).viewing
        #expect(
            retry.run(viewing: inactive, seeing: ended, isShowing: false, hasRoute: true) == .idle)
        #expect(
            retry.run(viewing: background, seeing: ended, isShowing: false, hasRoute: true)
                == .idle)
        #expect(
            retry.run(viewing: active, seeing: ended, isShowing: false, hasRoute: false) == .idle)
        #expect(
            retry.run(viewing: active, seeing: ended, isShowing: true, hasRoute: true) == .idle)
        #expect(
            retry.run(viewing: active, seeing: ended, isShowing: false, hasRoute: true)
                == .scheduled(attempt: 0, opens: 1, delay: TerminalAutoRetry.defaultDelays[0]))
    }

    @Test func autoRetryIgnoresClosedAndNonEndedStates() {
        let retry = TerminalAutoRetry()
        let store = TerminalGridStore(sampleGrid())
        let nonEnded: [Seeing] = [.closed, .opening, .paused(store), .reopening(store)]

        for seeing in nonEnded {
            #expect(!seeing.isEnded)
            #expect(
                retry.run(
                    viewing: .running(opens: 1), seeing: seeing, isShowing: false, hasRoute: true)
                    == .idle)
        }
        #expect(Seeing.ended("lost", last: nil).isEnded)
    }

    @Test func watchedHostResolvesDirectRelayedAndMissingMachines() async throws {
        let refused = Reached.unreached(why: Explained("refused"), since: nil)
        let direct = emptyMachine("mac", reached: refused)
        let relayed = Machine(
            name: "vps", at: At(via: "hub", on: "vps"), reached: refused,
            mainOrchestrator: nil, held: .untold, tally: Tally(waiting: 0, dots: 0, busy: 0))
        try await withLuned(watching: "hub", machines: [direct, relayed]) { luned in
            #expect(luned.watchedHost(for: FakeTerminalKey(machine: "mac", visitKey: "1")) == "mac")
            #expect(luned.watchedHost(for: FakeTerminalKey(machine: "vps", visitKey: "2")) == "hub")
            #expect(luned.watchedHost(for: FakeTerminalKey(machine: "box", visitKey: "3")) == nil)
        }
    }

    @Test func manualRetryPreventsOverlapAndCoordinatesSingleOpenWithReachedRoute() throws {
        var retry = TerminalManualRetry()
        let route = At(via: "hub", on: "vps")
        let backup = At(via: "mac", on: "vps")
        let ended = Seeing.ended("refused", last: TerminalGridStore(sampleGrid()))
        let retrying = ended.retrying
        func begin() -> UInt64? { retry.begin(seeing: ended) }
        func finish(_ attempt: UInt64, route: At?) -> Bool {
            retry.finish(attempt: attempt, isViewing: true, seeing: retrying, reachedRoute: route)
        }
        func routeReopen(_ route: At) -> Bool {
            retry.shouldReopenForRoute(route, seeing: retrying, isSceneActive: true)
        }

        let first = try #require(begin())
        #expect(retry.isRefreshing)
        #expect(begin() == nil)
        #expect(routeReopen(route))
        #expect(!finish(first, route: route))
        #expect(!retry.isRefreshing)

        let second = try #require(begin())
        #expect(finish(second, route: route))
        #expect(!routeReopen(route))
        #expect(routeReopen(backup))

        let third = try #require(begin())
        #expect(finish(third, route: route))
        retry.noteRouteLost()
        #expect(routeReopen(route))

        let cancelled = try #require(begin())
        retry.cancel()
        #expect(!retry.isRefreshing)
        #expect(!finish(cancelled, route: nil))
    }

    @Test func manualRetryIsNoOpForClosedTerminals() throws {
        var retry = TerminalManualRetry()
        let route = At(via: "mac", on: nil)
        guard case .closed = Seeing.closed.retrying else {
            Issue.record("expected closed to remain closed on retry")
            return
        }
        let closedBegin = retry.begin(seeing: .closed)
        #expect(closedBegin == nil)
        #expect(!retry.isRefreshing)
        let closedRoute = retry.shouldReopenForRoute(route, seeing: .closed, isSceneActive: true)
        #expect(!closedRoute)

        let started = retry.begin(seeing: .ended("refused", last: nil))
        let attempt = try #require(started)
        let finished = retry.finish(
            attempt: attempt, isViewing: true, seeing: .closed, reachedRoute: route)
        #expect(!finished)
        #expect(!retry.isRefreshing)
    }
}

private func gridWithRows(_ texts: [String]) -> TerminalGrid {
    TerminalGrid(
        width: 80,
        rows: texts.map { Row(runs: [], text: $0) },
        cursor: nil,
        scrolledBack: 0,
        scrollback: 0,
        foreground: Rgb(red: 255, green: 255, blue: 255),
        background: Rgb(red: 0, green: 0, blue: 0))
}
