import LunePhone
import Observation
import SwiftUI
import Testing
import UIKit

@testable import Lune

@MainActor
@Observable
private final class ScrollbackStage {
    var viewport: TerminalSize?
    var pages: [Int32] = []
}

private struct ScrollbackHost: View {
    @Bindable var stage: ScrollbackStage
    let store: TerminalGridStore
    @State private var textSize = TerminalTextSize.automatic
    @State private var typing = false

    var body: some View {
        TerminalScreen(
            store: store,
            font: TerminalFont(dynamicTypeSize: .large), textSize: $textSize, typing: $typing,
            viewport: $stage.viewport, holdingSize: false, isActive: true,
            input: TerminalInput(
                typed: { _ in }, pasted: {}, deleted: {},
                scroll: { stage.pages.append($0) }, keystrokes: 0)
        )
        .safeAreaInset(edge: .top, spacing: 0) { Color.clear.frame(height: 50) }
        .safeAreaInset(edge: .bottom, spacing: 0) { Color.clear.frame(height: 50) }
        .frame(width: 300, height: 600)
        .environment(AnnouncementBus(deliver: { _ in }))
    }
}

@MainActor
private final class ShownTerminal {
    private static let waitsMax = 200
    private static let rowCount = 80
    private static let cursorRow = 40

    let stage = ScrollbackStage()
    let store: TerminalGridStore
    let liveInset: CGFloat
    private let window: UIWindow
    private let scroll: UIScrollView

    init() async throws {
        let scene = try #require(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        store = TerminalGridStore(
            TerminalGrid(
                width: 80,
                rows: (0..<ShownTerminal.rowCount).map { Row(runs: [], text: "line-\($0)") },
                cursor: TerminalCursor(
                    row: UInt16(ShownTerminal.cursorRow), column: 2, shape: .block),
                scrolledBack: 0, scrollback: 100,
                foreground: Rgb(red: 255, green: 255, blue: 255),
                background: Rgb(red: 0, green: 0, blue: 0)))
        window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(
            rootView: ScrollbackHost(stage: stage, store: store))
        window.isHidden = false
        let opened = window
        try await ShownTerminal.until {
            ShownTerminal.scrollView(in: opened).map(ShownTerminal.centersCursor) ?? false
        }
        scroll = try #require(ShownTerminal.scrollView(in: window))
        liveInset = scroll.adjustedContentInset.top
    }

    var barHeight: CGFloat { scroll.adjustedContentInset.top - liveInset }

    var offset: CGPoint { scroll.contentOffset }

    var start: CGFloat { -scroll.adjustedContentInset.top }

    var end: CGFloat {
        scroll.contentSize.height + scroll.adjustedContentInset.bottom - scroll.bounds.height
    }

    func close() {
        window.isHidden = true
    }

    func move(to top: CGFloat, across left: CGFloat = 0) async throws {
        scroll.setContentOffset(CGPoint(x: left, y: top), animated: false)
        try await Task.sleep(for: .milliseconds(50))
    }

    func scrollBack() async throws {
        show(scrolledBack: 5)
        try await until { barHeight > 0 }
    }

    func returnToLive() async throws {
        show(scrolledBack: 0)
        try await until { barHeight == 0 }
    }

    func until(_ reached: () -> Bool) async throws {
        try await ShownTerminal.until(reached)
    }

    private func show(scrolledBack: UInt32) {
        store.apply(
            GridDelta(
                scroll: nil, rows: [], cursor: store.cursor, scrolledBack: scrolledBack,
                scrollback: store.scrollback))
    }

    private static func until(_ reached: () -> Bool) async throws {
        for _ in 0..<waitsMax where !reached() {
            try await Task.sleep(for: .milliseconds(10))
        }
        try #require(reached())
    }

    private static func centersCursor(_ scroll: UIScrollView) -> Bool {
        let insets = scroll.adjustedContentInset
        let visible = scroll.bounds.inset(by: insets)
        let rowHeight = scroll.contentSize.height / CGFloat(rowCount)
        let cursorMiddle = (CGFloat(cursorRow) + 0.5) * rowHeight
        return insets.bottom > 0 && abs(visible.midY - cursorMiddle) < 1
    }

    private static func scrollView(in window: UIWindow) -> UIScrollView? {
        var pending: [UIView] = [window]
        while let view = pending.popLast() {
            if let found = view as? UIScrollView { return found }
            pending += view.subviews
        }
        return nil
    }
}

@MainActor
struct TerminalScrollbackBarTests {
    @Test func theBarTakesRoomFromTheRowsButNotFromTheViewport() async throws {
        let shown = try await ShownTerminal()
        defer { shown.close() }
        let live = try #require(shown.stage.viewport)

        try await shown.move(to: shown.start)
        try await shown.scrollBack()
        #expect(shown.barHeight >= Palette.Spacing.touchTarget)
        #expect(abs(shown.offset.y - shown.start) < 1)
        #expect(shown.stage.viewport == live)

        try await shown.returnToLive()
        #expect(abs(shown.offset.y - shown.start) < 1)
        #expect(shown.stage.viewport == live)
        #expect(shown.stage.pages.isEmpty)
    }

    @Test func returningToLiveFromTheEndRestsAtTheEnd() async throws {
        let shown = try await ShownTerminal()
        defer { shown.close() }

        try await shown.scrollBack()
        try await shown.move(to: shown.end, across: 40)
        try await shown.returnToLive()
        try await shown.until { abs(shown.offset.y - shown.end) < 1 }
        #expect(shown.offset.x == 40)
        #expect(shown.stage.pages.isEmpty)
    }

    @Test func aPullPastTheEndPagesTowardLive() async throws {
        let shown = try await ShownTerminal()
        defer { shown.close() }

        try await shown.scrollBack()
        try await shown.move(to: shown.end)
        #expect(shown.stage.pages.isEmpty)
        try await shown.move(to: shown.end + 60)
        #expect(shown.stage.pages == [-shown.store.halfPage])
    }

    @Test func onePullPagesOnceThoughTheBarArrivesUnderIt() async throws {
        let shown = try await ShownTerminal()
        defer { shown.close() }

        try await shown.move(to: shown.start - 60)
        #expect(shown.stage.pages == [shown.store.halfPage])
        try await shown.scrollBack()
        try await shown.move(to: shown.start)
        try await shown.move(to: shown.start - 60)
        #expect(shown.stage.pages == [shown.store.halfPage])
    }

    @Test func aShrinkingScreenJumpsToTheCursorOnlyWhileTypingLive() {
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
