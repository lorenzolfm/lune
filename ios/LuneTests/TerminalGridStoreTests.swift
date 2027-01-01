import LunePhone
import Observation
import Testing

@testable import Lune

nonisolated private final class FakeStoreTerminalView: TerminalView, @unchecked Sendable {
    init() {
        super.init(noHandle: .init())
    }

    required init(unsafeFromHandle handle: UInt64) {
        super.init(unsafeFromHandle: handle)
    }
}

@MainActor
struct TerminalGridStoreTests {
    private func makeGrid(
        _ texts: [String],
        cursor: TerminalCursor? = nil,
        scrolledBack: UInt32 = 0,
        scrollback: UInt32 = 0
    ) -> TerminalGrid {
        TerminalGrid(
            width: 80,
            rows: texts.map { Row(runs: [], text: $0) },
            cursor: cursor,
            scrolledBack: scrolledBack,
            scrollback: scrollback,
            foreground: Rgb(red: 255, green: 255, blue: 255),
            background: Rgb(red: 0, green: 0, blue: 0))
    }

    @Test func applyingDeltasMutatesStoreRowsInPlaceWithoutBufferReallocation() throws {
        let store = TerminalGridStore(makeGrid(["a", "b", "c", "d"]))
        let view = FakeStoreTerminalView()
        let seeing = Seeing.shown(store, through: view)
        let initialPointer = try #require(store.withRowsUnsafeBufferPointer(\.baseAddress))

        seeing.apply(
            GridDelta(
                scroll: nil,
                rows: [ChangedRow(index: 1, row: Row(runs: [], text: "B"))],
                cursor: TerminalCursor(row: 1, column: 2, shape: .block),
                scrolledBack: 0,
                scrollback: 0),
            from: view)
        #expect(store.withRowsUnsafeBufferPointer(\.baseAddress) == initialPointer)
        #expect(store.revision == 1)
        #expect((0..<store.rowCount).map { store.row(at: $0).text } == ["a", "B", "c", "d"])

        seeing.apply(
            GridDelta(
                scroll: .up(rows: 1),
                rows: [ChangedRow(index: 3, row: Row(runs: [], text: "e"))],
                cursor: TerminalCursor(row: 3, column: 1, shape: .block),
                scrolledBack: 0,
                scrollback: 5),
            from: view)
        #expect(store.withRowsUnsafeBufferPointer(\.baseAddress) == initialPointer)
        #expect(store.revision == 2)
        #expect((0..<store.rowCount).map { store.row(at: $0).text } == ["B", "c", "d", "e"])

        seeing.apply(
            GridDelta(
                scroll: .down(rows: 2),
                rows: [
                    ChangedRow(index: 0, row: Row(runs: [], text: "x")),
                    ChangedRow(index: 1, row: Row(runs: [], text: "y")),
                ],
                cursor: nil,
                scrolledBack: 2,
                scrollback: 5),
            from: view)
        #expect(store.withRowsUnsafeBufferPointer(\.baseAddress) == initialPointer)
        #expect(store.revision == 3)
        #expect((0..<store.rowCount).map { store.row(at: $0).text } == ["x", "y", "B", "c"])
    }

    @Test func storeOnlyNotifiesMetadataObserversWhenValuesChange() {
        let store = TerminalGridStore(makeGrid(["a", "b", "c", "d"]))
        let revisionChanges = LockedBox(0)
        let metadataChanges = LockedBox(0)

        withObservationTracking {
            _ = store.revision
        } onChange: {
            revisionChanges.withLock { $0 += 1 }
        }
        withObservationTracking {
            _ = store.cursor
            _ = store.scrolledBack
            _ = store.scrollback
            _ = store.width
            _ = store.rowCount
            _ = store.background
            _ = store.foreground
        } onChange: {
            metadataChanges.withLock { $0 += 1 }
        }

        store.apply(
            GridDelta(
                scroll: nil,
                rows: [ChangedRow(index: 0, row: Row(runs: [], text: "A"))],
                cursor: nil,
                scrolledBack: 0,
                scrollback: 0))

        #expect(revisionChanges.withLock { $0 } == 1)
        #expect(metadataChanges.withLock { $0 } == 0)

        store.apply(
            GridDelta(
                scroll: nil,
                rows: [ChangedRow(index: 1, row: Row(runs: [], text: "B"))],
                cursor: TerminalCursor(row: 1, column: 0, shape: .block),
                scrolledBack: 0,
                scrollback: 0))

        #expect(metadataChanges.withLock { $0 } == 1)
    }

    @Test func storeDerivedFlagsStayQuietAcrossCursorMovesAndLiveScrollbackGrowth() {
        let store = TerminalGridStore(
            makeGrid(
                ["a", "b", "c", "d"],
                cursor: TerminalCursor(row: 0, column: 0, shape: .block),
                scrollback: 10))
        let flagChanges = LockedBox(0)

        withObservationTracking {
            _ = store.hasCursor
            _ = store.isScrolledBack
            _ = store.atOldest
        } onChange: {
            flagChanges.withLock { $0 += 1 }
        }

        for step in 1...5 {
            store.apply(
                GridDelta(
                    scroll: .up(rows: 1),
                    rows: [ChangedRow(index: 3, row: Row(runs: [], text: "line-\(step)"))],
                    cursor: TerminalCursor(row: 3, column: UInt16(step), shape: .block),
                    scrolledBack: 0,
                    scrollback: 10 + UInt32(step)))
        }
        #expect(flagChanges.withLock { $0 } == 0)
        #expect(store.hasCursor && !store.isScrolledBack && !store.atOldest)

        store.apply(
            GridDelta(
                scroll: nil,
                rows: [ChangedRow(index: 0, row: Row(runs: [], text: "hidden"))],
                cursor: nil, scrolledBack: 0, scrollback: 15))
        #expect(flagChanges.withLock { $0 } == 1)
        #expect(!store.hasCursor)

        withObservationTracking {
            _ = store.isScrolledBack
            _ = store.atOldest
        } onChange: {
            flagChanges.withLock { $0 += 1 }
        }
        store.apply(
            GridDelta(
                scroll: nil,
                rows: [ChangedRow(index: 0, row: Row(runs: [], text: "oldest"))],
                cursor: nil, scrolledBack: 15, scrollback: 15))
        #expect(flagChanges.withLock { $0 } == 2)
        #expect(store.isScrolledBack && store.atOldest)
    }

    @Test func manualRetryCannotReplaceALiveStream() {
        let store = TerminalGridStore(makeGrid(["prompt"]))
        let view = FakeStoreTerminalView()
        let live = Seeing.shown(store, through: view)
        var retry = TerminalManualRetry.idle
        let started = retry.begin(viewing: .running(opens: 1), seeing: live)
        #expect(!started)
        retry = .refreshing
        let reopened = retry.finish(seeing: live, reachedRoute: At(via: "mac", on: nil))
        #expect(!reopened)
        #expect(retry == .idle)
        guard case .shown(let retained, let stream) = live.retrying else {
            Issue.record("expected the live stream to stay attached")
            return
        }
        #expect(retained === store)
        #expect(stream === view)
    }

    @Test func seeingShownReusesExistingStoreAndSkipsStateTransitionForSameView() {
        let firstView = FakeStoreTerminalView()
        let secondView = FakeStoreTerminalView()

        guard
            case .shown(let store, let initialView) = Seeing.opening.shown(
                makeGrid(["a", "b"]), through: firstView)
        else {
            Issue.record("expected opening.shown to create a shown state")
            return
        }
        #expect(initialView === firstView)
        #expect(store.rowCount == 2)

        let live = Seeing.shown(store, through: firstView)
        let refreshed = live.shown(makeGrid(["x", "y", "z"]), through: firstView)
        #expect(refreshed == nil)
        #expect(store.rowCount == 3)
        #expect(store.row(at: 2).text == "z")

        for prior in [
            Seeing.paused(store),
            Seeing.reopening(store),
            Seeing.ended("lost", last: store),
            Seeing.shown(store, through: firstView),
        ] {
            guard
                case .shown(let reused, let attachedView) = prior.shown(
                    makeGrid(["r"]), through: secondView)
            else {
                Issue.record("expected reconnect shown to return a shown state")
                return
            }
            #expect(reused === store)
            #expect(attachedView === secondView)
            #expect(store.rowCount == 1)
            #expect(store.row(at: 0).text == "r")
        }

        guard
            case .shown(let fresh, let attachedView) = Seeing.ended("lost", last: nil).shown(
                makeGrid(["fresh"]), through: secondView)
        else {
            Issue.record("expected ended without store to create a new store")
            return
        }
        #expect(fresh !== store)
        #expect(attachedView === secondView)
    }
}

extension TerminalGridStoreTests {
    @Test func rowVersionsShiftOnScrollAndUpdateOnlyChangedRows() {
        let store = TerminalGridStore(makeGrid(["a", "b", "c", "d"]))
        func versions() -> [UInt64] {
            (0..<store.rowCount).map { store.versionedRow(at: $0).version }
        }

        let initial = versions()
        #expect(Set(initial).count == 4)

        store.apply(
            GridDelta(
                scroll: nil, rows: [ChangedRow(index: 1, row: Row(runs: [], text: "B"))],
                cursor: nil, scrolledBack: 0, scrollback: 0))
        let edited = versions()
        #expect(edited[0] == initial[0])
        #expect(edited[2...] == initial[2...])
        #expect(edited[1] > (initial.max() ?? 0))

        store.apply(
            GridDelta(
                scroll: .up(rows: 1),
                rows: [ChangedRow(index: 3, row: Row(runs: [], text: "e"))],
                cursor: nil, scrolledBack: 0, scrollback: 1))
        let scrolledUp = versions()
        #expect(Array(scrolledUp[0..<3]) == Array(edited[1..<4]))
        #expect(scrolledUp[3] > edited[1])

        store.apply(
            GridDelta(
                scroll: .down(rows: 2),
                rows: [
                    ChangedRow(index: 0, row: Row(runs: [], text: "x")),
                    ChangedRow(index: 1, row: Row(runs: [], text: "y")),
                ],
                cursor: nil, scrolledBack: 2, scrollback: 2))
        let scrolledDown = versions()
        #expect(scrolledDown[0] > scrolledUp[3])
        #expect(scrolledDown[1] > scrolledDown[0])
        #expect(Array(scrolledDown[2..<4]) == Array(scrolledUp[0..<2]))

        let seen = Set(initial + edited + scrolledUp + scrolledDown)
        store.replace(with: makeGrid(["p", "q", "r"]))
        let replaced = versions()
        #expect(replaced.count == 3)
        #expect(Set(replaced).count == 3)
        #expect(Set(replaced).isDisjoint(with: seen))
    }
}
