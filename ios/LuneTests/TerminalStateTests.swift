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
        let grid = sampleGrid()
        let paused = Seeing.paused(grid)
        #expect(paused.status(failed: nil) == nil)
        #expect(paused.status(failed: "network lost") == .error("network lost"))

        let resumed = paused.resumed
        guard case .reopening(let reopened) = resumed else {
            Issue.record("expected paused to transition to reopening on resume")
            return
        }
        #expect(reopened == grid)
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
        let grid = sampleGrid()

        let endedWithGrid = Seeing.ended("timeout", last: grid).resumed
        guard case .ended(let whyWithGrid, let lastWithGrid) = endedWithGrid else {
            Issue.record("expected ended with grid to remain ended on resume")
            return
        }
        #expect(whyWithGrid == "timeout")
        #expect(lastWithGrid == grid)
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
        let grid = sampleGrid()

        guard case .opening = Seeing.opening.resumed else {
            Issue.record("expected opening to remain opening on resume")
            return
        }
        #expect(Seeing.opening.status(failed: nil) == nil)

        guard case .reopening(let reopened) = Seeing.reopening(grid).resumed else {
            Issue.record("expected reopening to remain reopening on resume")
            return
        }
        #expect(reopened == grid)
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

    @Test func lifecycleGatesViewingAndSizeHoldingOnActiveTabAndForegroundScene() {
        let active = TerminalLifecycle(isActive: true, isSceneActive: true)
        let hidden = TerminalLifecycle(isActive: false, isSceneActive: true)
        let backgrounded = TerminalLifecycle(isActive: true, isSceneActive: false)
        let hiddenAndBackgrounded = TerminalLifecycle(isActive: false, isSceneActive: false)

        #expect(active.isForegroundActive)
        #expect(!hidden.isForegroundActive)
        #expect(!backgrounded.isForegroundActive)
        #expect(!hiddenAndBackgrounded.isForegroundActive)

        let activeViewing = active.viewing(opens: 1)
        let hiddenViewing = hidden.viewing(opens: 1)
        let backgroundedViewing = backgrounded.viewing(opens: 1)

        #expect(activeViewing.shouldStream)
        #expect(!hiddenViewing.shouldStream)
        #expect(!backgroundedViewing.shouldStream)
        #expect(activeViewing != hiddenViewing)
        #expect(activeViewing != backgroundedViewing)

        let activeHolding = active.sizeHolding(
            opens: 1, sizeMode: .wantPhone, isShown: true, hasViewport: true)
        let hiddenHolding = hidden.sizeHolding(
            opens: 1, sizeMode: .wantPhone, isShown: true, hasViewport: true)
        let backgroundedHolding = backgrounded.sizeHolding(
            opens: 1, sizeMode: .wantPhone, isShown: true, hasViewport: true)

        #expect(activeHolding.shouldHold)
        #expect(!hiddenHolding.shouldHold)
        #expect(!backgroundedHolding.shouldHold)
        #expect(activeHolding != hiddenHolding)
        #expect(activeHolding != backgroundedHolding)
    }

    @Test func lifecyclePreservesDesktopSizeModeAndReadinessChecksAcrossTabReturn() {
        let active = TerminalLifecycle(isActive: true, isSceneActive: true)
        let desktopHolding = active.sizeHolding(
            opens: 2, sizeMode: .desktop, isShown: true, hasViewport: true)
        let notShownHolding = active.sizeHolding(
            opens: 2, sizeMode: .wantPhone, isShown: false, hasViewport: true)
        let missingViewportHolding = active.sizeHolding(
            opens: 2, sizeMode: .wantPhone, isShown: true, hasViewport: false)
        let readyPhoneHolding = active.sizeHolding(
            opens: 2, sizeMode: .wantPhone, isShown: true, hasViewport: true)

        #expect(!desktopHolding.shouldHold)
        #expect(!notShownHolding.shouldHold)
        #expect(!missingViewportHolding.shouldHold)
        #expect(readyPhoneHolding.shouldHold)
    }

    @Test func lifecycleGatesRouteReconnectRetriesOnActiveTabAndScene() {
        let grid = sampleGrid()
        let active = TerminalLifecycle(isActive: true, isSceneActive: true)
        let hidden = TerminalLifecycle(isActive: false, isSceneActive: true)
        let backgrounded = TerminalLifecycle(isActive: true, isSceneActive: false)

        #expect(active.shouldRetry(routeReached: true, seeing: .paused(grid)))
        #expect(active.shouldRetry(routeReached: true, seeing: .ended("lost", last: grid)))
        #expect(active.shouldRetry(routeReached: true, seeing: .opening))
        #expect(!active.shouldRetry(routeReached: false, seeing: .paused(grid)))
        #expect(!active.shouldRetry(routeReached: true, seeing: .closed))

        #expect(!hidden.shouldRetry(routeReached: true, seeing: .paused(grid)))
        #expect(!hidden.shouldRetry(routeReached: true, seeing: .ended("lost", last: grid)))
        #expect(!hidden.shouldRetry(routeReached: true, seeing: .opening))

        #expect(!backgrounded.shouldRetry(routeReached: true, seeing: .paused(grid)))
        #expect(!backgrounded.shouldRetry(routeReached: true, seeing: .ended("lost", last: grid)))
    }
}
