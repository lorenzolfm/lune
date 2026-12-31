import LunePhone
import Observation
import SwiftUI
import Testing
import UIKit

@testable import Lune

nonisolated private final class FakeScreenTerminalView: TerminalView, @unchecked Sendable {
    init() {
        super.init(noHandle: .init())
    }

    required init(unsafeFromHandle handle: UInt64) {
        super.init(unsafeFromHandle: handle)
    }
}

@MainActor
@Observable
private final class Stage {
    var isActive = true
    var height: CGFloat = 600
    var viewport: TerminalSize?
    var laidOut: CGFloat = 0
}

private struct Staged: View {
    @Bindable var stage: Stage
    let store: TerminalGridStore
    @State private var textSize = TerminalTextSize.automatic
    @State private var typing = false

    var body: some View {
        TerminalScreen(
            store: store,
            font: TerminalFont(dynamicTypeSize: .large), textSize: $textSize, typing: $typing,
            viewport: $stage.viewport, holdingSize: false, isActive: stage.isActive, input: nil
        )
        .onGeometryChange(for: CGFloat.self) {
            $0.size.height
        } action: {
            stage.laidOut = $0
        }
        .frame(width: 300, height: stage.height)
        .environment(AnnouncementBus(deliver: { _ in }))
    }
}

private final class BodyCounters {
    var contentEvaluations = 0
    var keyBarEvaluations = 0
}

private struct CountedKeyBar: View {
    let counters: BodyCounters
    @Binding var ctrl: Bool
    @Binding var typing: Bool

    var body: some View {
        counters.keyBarEvaluations += 1
        return KeyBar(ctrl: $ctrl, typing: $typing, press: { _ in }, type: { _ in })
    }
}

private struct StreamedHost: View {
    @State private var seeing: Seeing
    @State private var textSize = TerminalTextSize.automatic
    @State private var typing = false
    @State private var ctrl = false
    @State private var viewport: TerminalSize?
    let counters: BodyCounters

    init(seeing: Seeing, counters: BodyCounters) {
        _seeing = State(initialValue: seeing)
        self.counters = counters
    }

    var body: some View {
        counters.contentEvaluations += 1
        return Group {
            if case .shown(let store, _) = seeing {
                TerminalScreen(
                    store: store,
                    font: TerminalFont(dynamicTypeSize: .large),
                    textSize: $textSize,
                    typing: $typing,
                    viewport: $viewport,
                    holdingSize: false,
                    isActive: true,
                    input: nil)
            }
        }
        .safeAreaInset(edge: .bottom) {
            if case .shown = seeing {
                CountedKeyBar(counters: counters, ctrl: $ctrl, typing: $typing)
            }
        }
        .frame(width: 300, height: 600)
        .environment(AnnouncementBus(deliver: { _ in }))
    }
}

@MainActor
struct TerminalScreenTests {
    private static let waitsMax = 200

    private func until(_ reached: () -> Bool) async throws {
        for _ in 0..<TerminalScreenTests.waitsMax where !reached() {
            try await Task.sleep(for: .milliseconds(10))
        }
        try #require(reached())
    }

    private func sampleStore(rowCount: Int = 1, cursor: TerminalCursor? = nil) -> TerminalGridStore
    {
        let rows = (0..<rowCount).map { index in
            Row(runs: [], text: index == 6 ? "" : "line-\(index)")
        }
        return TerminalGridStore(
            TerminalGrid(
                width: 80, rows: rows, cursor: cursor, scrolledBack: 0, scrollback: 10,
                foreground: Rgb(red: 255, green: 255, blue: 255),
                background: Rgb(red: 0, green: 0, blue: 0)))
    }

    @Test func aHiddenTerminalKeepsTheSizeItWasShownAt() async throws {
        let scene = try #require(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let stage = Stage()
        let store = TerminalGridStore(
            TerminalGrid(
                width: 4, rows: [Row(runs: [], text: "")], cursor: nil, scrolledBack: 0,
                scrollback: 0, foreground: Rgb(red: 255, green: 255, blue: 255),
                background: Rgb(red: 0, green: 0, blue: 0)))
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(
            rootView: Staged(stage: stage, store: store))
        window.isHidden = false
        defer { window.isHidden = true }

        try await until { stage.laidOut == 600 && stage.viewport != nil }
        let tall = try #require(stage.viewport)

        stage.isActive = false
        stage.height = 300
        try await until { stage.laidOut == 300 }
        #expect(stage.viewport == tall)

        stage.isActive = true
        try await until { stage.viewport != tall }
        let short = try #require(stage.viewport)
        #expect(short.rows() < tall.rows())
        #expect(short.columns() == tall.columns())

        stage.isActive = false
        stage.viewport = nil
        stage.height = 600
        try await until { stage.laidOut == 600 }
        #expect(stage.viewport == nil)

        stage.isActive = true
        try await until { stage.viewport != nil }
        #expect(stage.viewport == tall)
    }

    private func trackInvalidations(_ read: () -> Void) -> LockedBox<Int> {
        let count = LockedBox(0)
        withObservationTracking(read) {
            count.withLock { $0 += 1 }
        }
        return count
    }

    @Test func deltasInvalidateGridCanvasWithoutReevaluatingControlsOrOverlay() {
        let store = sampleStore(
            rowCount: 20, cursor: TerminalCursor(row: 2, column: 4, shape: .block))
        let view = FakeScreenTerminalView()
        let seeing = Seeing.shown(store, through: view)
        let canvas = GridCanvas(
            store: store, size: 12, cell: CGSize(width: 8, height: 16), visibleRows: 0..<10)
        let controls = TerminalControls(
            store: store, font: TerminalFont(dynamicTypeSize: .large),
            textSize: .constant(.automatic), scroll: { _ in }, paste: {})
        let overlay = TerminalScrolledBackOverlay(store: store, input: nil)
        let announcer = TerminalScrollbackAnnouncer(store: store, isActive: true)
        let canvasInvalidations = LockedBox(0)
        let controlsInvalidations = trackInvalidations { _ = controls.body }
        let overlayInvalidations = trackInvalidations { _ = overlay.body }
        let announcerInvalidations = trackInvalidations { _ = announcer.body }

        for frame in 0..<5 {
            withObservationTracking {
                _ = canvas.body
            } onChange: {
                canvasInvalidations.withLock { $0 += 1 }
            }
            seeing.apply(
                GridDelta(
                    scroll: nil,
                    rows: [ChangedRow(index: 0, row: Row(runs: [], text: "frame-\(frame)"))],
                    cursor: TerminalCursor(row: 2, column: UInt16(5 + frame), shape: .block),
                    scrolledBack: 0,
                    scrollback: 10 + UInt32(frame + 1)),
                from: view)
        }

        #expect(canvasInvalidations.withLock { $0 } == 5)
        #expect(controlsInvalidations.withLock { $0 } == 0)
        #expect(overlayInvalidations.withLock { $0 } == 0)
        #expect(announcerInvalidations.withLock { $0 } == 0)

        seeing.apply(
            GridDelta(
                scroll: nil,
                rows: [ChangedRow(index: 0, row: Row(runs: [], text: "scrolled"))],
                cursor: store.cursor, scrolledBack: 3, scrollback: store.scrollback),
            from: view)
        #expect(controlsInvalidations.withLock { $0 } == 1)
        #expect(overlayInvalidations.withLock { $0 } == 1)
        #expect(announcerInvalidations.withLock { $0 } == 1)
    }

    @Test func deltasDoNotReevaluateTerminalHostOrKeyBar() async throws {
        let store = sampleStore(
            rowCount: 20, cursor: TerminalCursor(row: 2, column: 4, shape: .block))
        let view = FakeScreenTerminalView()
        let seeing = Seeing.shown(store, through: view)
        let scene = try #require(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let counters = BodyCounters()
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(
            rootView: StreamedHost(seeing: seeing, counters: counters))
        window.isHidden = false
        defer { window.isHidden = true }

        try await until { counters.contentEvaluations > 0 && counters.keyBarEvaluations > 0 }
        let contentBefore = counters.contentEvaluations
        let keyBarBefore = counters.keyBarEvaluations

        for frame in 0..<10 {
            seeing.apply(
                GridDelta(
                    scroll: nil,
                    rows: [ChangedRow(index: 1, row: Row(runs: [], text: "stream-\(frame)"))],
                    cursor: store.cursor, scrolledBack: store.scrolledBack,
                    scrollback: store.scrollback),
                from: view)
        }
        try await Task.sleep(for: .milliseconds(50))

        #expect(counters.contentEvaluations == contentBefore)
        #expect(counters.keyBarEvaluations == keyBarBefore)
        #expect(store.revision == 10)
    }

    private func makeAccessibilityRows(
        store: TerminalGridStore,
        visibleRows: Range<Int>?
    ) -> TerminalAccessibilityRows {
        TerminalAccessibilityRows(
            store: store, cell: CGSize(width: 8, height: 16), visibleRows: visibleRows,
            typing: .constant(false), input: nil, scrollToCursor: {})
    }

    @Test func accessibilityRowsRenderOnlyVisibleRangeAndPreserveCursorAnnouncement() {
        let cursor = TerminalCursor(row: 7, column: 3, shape: .block)
        let store = sampleStore(rowCount: 40, cursor: cursor)
        let scoped = makeAccessibilityRows(store: store, visibleRows: 5..<10)

        #expect(scoped.rowIndices == 5..<10)
        #expect(
            scoped.spokenLines == [
                "line-5",
                "Blank line",
                "line-7, cursor at column 4",
                "line-8",
                "line-9",
            ])

        let unscoped = makeAccessibilityRows(store: store, visibleRows: nil)
        #expect(unscoped.rowIndices == 0..<40)
        #expect(unscoped.spokenLines.count == 40)

        let clamped = makeAccessibilityRows(store: store, visibleRows: -4..<100)
        #expect(clamped.rowIndices == 0..<40)

        let rowInvalidations = LockedBox(0)
        withObservationTracking {
            _ = scoped.body
        } onChange: {
            rowInvalidations.withLock { $0 += 1 }
        }
        store.apply(
            GridDelta(
                scroll: nil,
                rows: [ChangedRow(index: 7, row: Row(runs: [], text: "updated"))],
                cursor: cursor, scrolledBack: 0, scrollback: 10))
        #expect(rowInvalidations.withLock { $0 } == 1)
        #expect(scoped.spokenLines[2] == "updated, cursor at column 4")
    }

    @Test func pinchGestureStateStartsAtOneAndUpdatesOnlyForValidMagnification() throws {
        let store = sampleStore()
        let font = TerminalFont(dynamicTypeSize: .large)
        let screen = TerminalScreen(
            store: store,
            font: font,
            textSize: .constant(.automatic),
            typing: .constant(false),
            viewport: .constant(nil),
            holdingSize: false,
            isActive: true,
            input: nil)

        let pinchedChild = Mirror(reflecting: screen).children.first { $0.label == "_pinched" }
        let gestureState = try #require(pinchedChild?.value as? GestureState<CGFloat>)
        #expect(gestureState.wrappedValue == 1)

        var pinched = gestureState.wrappedValue
        for invalid in [CGFloat.nan, .infinity, -.infinity, 0, -1.5] {
            TerminalScreen.updatePinch(invalid, into: &pinched)
            #expect(pinched == 1)
        }

        TerminalScreen.updatePinch(1.5, into: &pinched)
        #expect(pinched == 1.5)
        let scaled = font.shownPoints(for: .automatic, magnification: pinched)
        #expect(scaled == font.readable * 1.5)

        for invalid in [CGFloat.nan, .infinity, -.infinity, 0, -0.5] {
            TerminalScreen.updatePinch(invalid, into: &pinched)
            #expect(pinched == 1.5)
        }
    }

    @Test func aFinishedPinchKeepsTheSizeItShowed() {
        let font = TerminalFont(dynamicTypeSize: .large)
        let magnification: CGFloat = 1.5
        let shown = font.shownPoints(for: .automatic, magnification: magnification)

        let committed = font.pinched(from: .automatic, by: magnification)

        #expect(!committed.isAutomatic)
        #expect(font.points(for: committed) == shown)
        #expect(font.shownPoints(for: committed, magnification: 1) == shown)
    }

    @Test(arguments: [CGFloat.nan, .infinity, -.infinity, 0, -2])
    func aPinchFinishedAtAnInvalidMagnificationKeepsTheTextSize(magnification: CGFloat) {
        let font = TerminalFont(dynamicTypeSize: .large)
        let manual = font.zoomedIn(from: .automatic)

        #expect(!manual.isAutomatic)
        #expect(font.pinched(from: manual, by: magnification) == manual)
        #expect(font.pinched(from: .automatic, by: magnification) == .automatic)
    }
}

extension TerminalScreenTests {
    @Test func scrollingBackKeepsViewportSizeUnchanged() async throws {
        let scene = try #require(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let stage = Stage()
        let store = sampleStore(
            rowCount: 20, cursor: TerminalCursor(row: 10, column: 2, shape: .block))
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(
            rootView: Staged(stage: stage, store: store))
        window.isHidden = false
        defer { window.isHidden = true }

        try await until { stage.laidOut == 600 && stage.viewport != nil }
        let liveViewport = try #require(stage.viewport)

        store.apply(
            GridDelta(
                scroll: nil, rows: [], cursor: store.cursor, scrolledBack: 5,
                scrollback: store.scrollback))
        try await Task.sleep(for: .milliseconds(50))
        #expect(store.isScrolledBack)
        #expect(stage.viewport == liveViewport)

        store.apply(
            GridDelta(
                scroll: nil, rows: [], cursor: store.cursor, scrolledBack: 0,
                scrollback: store.scrollback))
        try await Task.sleep(for: .milliseconds(50))
        #expect(!store.isScrolledBack)
        #expect(stage.viewport == liveViewport)
    }

    @Test func visibleHeightShrinkDoesNotJumpToCursorWhileScrolledBack() {
        #expect(
            TerminalScreen.shouldScrollToCursorOnResize(
                typing: true, isScrolledBack: false, before: 600, after: 540))
        #expect(
            !TerminalScreen.shouldScrollToCursorOnResize(
                typing: true, isScrolledBack: true, before: 600, after: 540))
        #expect(
            !TerminalScreen.shouldScrollToCursorOnResize(
                typing: false, isScrolledBack: false, before: 600, after: 540))
        #expect(
            !TerminalScreen.shouldScrollToCursorOnResize(
                typing: true, isScrolledBack: false, before: 540, after: 600))
    }
}
