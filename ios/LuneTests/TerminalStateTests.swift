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
            let recorded = retry.recordAttempt()
            #expect(recorded)
        }

        #expect(retry.attempts == retry.maxAttempts)
        #expect(!retry.canRetry)
        #expect(
            retry.run(
                viewing: .running(opens: 99), seeing: ended, isShowing: false, hasRoute: true)
                == .idle)
        let excess = retry.recordAttempt()
        #expect(!excess)
    }

    @Test func autoRetryResumesAfterResetAndRespectsActivityRouteAndInFlightShow() {
        var retry = TerminalAutoRetry()
        let ended = Seeing.ended("timeout", last: nil)
        for _ in 0..<retry.maxAttempts {
            let recorded = retry.recordAttempt()
            #expect(recorded)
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

    @Test func recoveredRouteSupersedesRefreshAndLeavesRetryAvailable() {
        var retry = TerminalManualRetry.idle
        let route = At(via: "hub", on: "vps")
        let run = TerminalRun.running(opens: 1)
        let store = TerminalGridStore(sampleGrid())
        let ended = Seeing.ended("refused", last: store)
        let retrying = ended.retrying
        func begin() -> Bool { retry.begin(viewing: run, seeing: ended) }
        func routeReopen(_ route: At?) -> Bool {
            retry.shouldReopenForRoute(route, viewing: run, seeing: retrying)
        }

        #expect(retrying.store === store)
        #expect(begin())
        #expect(!begin())
        #expect(!routeReopen(nil))
        #expect(retry == .refreshing)
        #expect(routeReopen(route))
        #expect(retry == .idle)
        let stale = retry.finish(seeing: retrying, reachedRoute: route)
        #expect(!stale)
        #expect(begin())
    }

    @Test func completedRetrySuppressesOnlyTheMatchingRouteUntilLoss() {
        var retry = TerminalManualRetry.idle
        let route = At(via: "hub", on: "vps")
        let backup = At(via: "mac", on: "vps")
        let run = TerminalRun.running(opens: 1)
        let ended = Seeing.ended("refused", last: nil)
        func begin() -> Bool { retry.begin(viewing: run, seeing: ended) }
        func finish(_ route: At?) -> Bool {
            retry.finish(seeing: ended.retrying, reachedRoute: route)
        }
        func routeReopen(_ route: At?) -> Bool {
            retry.shouldReopenForRoute(route, viewing: run, seeing: ended.retrying)
        }

        #expect(begin())
        #expect(finish(route))
        #expect(!routeReopen(route))
        #expect(routeReopen(backup))

        #expect(begin())
        #expect(finish(route))
        #expect(!routeReopen(nil))
        #expect(routeReopen(route))

        #expect(begin())
        #expect(finish(nil))
        #expect(retry == .idle)
        #expect(routeReopen(route))
    }

    @Test func onlyActiveEndedTerminalsCanStartManualRetry() {
        var retry = TerminalManualRetry.idle
        let route = At(via: "mac", on: nil)
        let run = TerminalRun.running(opens: 1)
        let store = TerminalGridStore(sampleGrid())
        let ended = Seeing.ended("refused", last: nil)
        func begin(_ viewing: TerminalRun, _ seeing: Seeing) -> Bool {
            retry.begin(viewing: viewing, seeing: seeing)
        }
        func routeReopen(_ viewing: TerminalRun, _ seeing: Seeing) -> Bool {
            retry.shouldReopenForRoute(route, viewing: viewing, seeing: seeing)
        }

        for seeing in [Seeing.closed, .opening, .paused(store), .reopening(store)] {
            #expect(!begin(run, seeing))
        }
        #expect(!begin(.idle, ended))
        #expect(!routeReopen(.idle, ended))
        #expect(!routeReopen(run, .closed))
        #expect(begin(run, ended))
        let reopened = retry.finish(seeing: .closed, reachedRoute: route)
        #expect(!reopened)
        #expect(retry == .idle)
        guard case .closed = Seeing.closed.retrying else {
            Issue.record("expected closed to remain closed on retry")
            return
        }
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
