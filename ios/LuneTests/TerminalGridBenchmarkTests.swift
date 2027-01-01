import Foundation
import LunePhone
import SwiftUI
import Testing

@testable import Lune

@MainActor
struct TerminalGridBenchmarkTests {
    private static let columns: UInt16 = 80
    private static let rowCount = 200
    private static let frameCount = 1_000

    private static func makeRow(_ label: String) -> Row {
        let padded = label.padding(toLength: Int(columns), withPad: " ", startingAt: 0)
        let run = Run(
            column: 0,
            width: columns,
            text: padded,
            foreground: Rgb(red: 230, green: 230, blue: 240),
            background: nil,
            bold: false,
            italic: false,
            underlined: false,
            struck: false)
        return Row(runs: [run], text: padded)
    }

    private static func makeGrid() -> TerminalGrid {
        let rows = (0..<rowCount).map { makeRow("initial-line-\($0)") }
        return TerminalGrid(
            width: columns,
            rows: rows,
            cursor: TerminalCursor(row: UInt16(rowCount - 1), column: 0, shape: .block),
            scrolledBack: 0,
            scrollback: 1_000,
            foreground: Rgb(red: 255, green: 255, blue: 255),
            background: Rgb(red: 0, green: 0, blue: 0))
    }

    private static func makeDeltas() -> [GridDelta] {
        (0..<frameCount).map { frame in
            let row = makeRow("streamed-output-frame-\(frame)")
            let cursor = TerminalCursor(
                row: UInt16(rowCount - 1),
                column: UInt16(frame % Int(columns)),
                shape: .block)
            if frame.isMultiple(of: 4) {
                return GridDelta(
                    scroll: .up(rows: 1),
                    rows: [ChangedRow(index: UInt16(rowCount - 1), row: row)],
                    cursor: cursor,
                    scrolledBack: 0,
                    scrollback: 1_000)
            }
            let target = UInt16(frame % rowCount)
            return GridDelta(
                scroll: nil,
                rows: [ChangedRow(index: target, row: row)],
                cursor: cursor,
                scrolledBack: 0,
                scrollback: 1_000)
        }
    }

    @Test func storeAppliesOneThousandDeltasFasterThanValueCopyBaseline() throws {
        let deltas = Self.makeDeltas()
        let clock = ContinuousClock()

        var baseline = Self.makeGrid()
        let baselineElapsed = clock.measure {
            for delta in deltas {
                let retained = baseline
                var mutated = retained
                withExtendedLifetime(retained) {
                    mutated.apply(delta)
                }
                baseline = mutated
            }
        }

        let store = TerminalGridStore(Self.makeGrid())
        let initialPointer = try #require(store.withRowsUnsafeBufferPointer(\.baseAddress))
        let storeElapsed = clock.measure {
            for delta in deltas {
                store.apply(delta)
            }
        }

        #expect(store.withRowsUnsafeBufferPointer(\.baseAddress) == initialPointer)
        #expect(store.revision == UInt64(Self.frameCount))
        for index in 0..<Self.rowCount {
            #expect(store.row(at: index).text == baseline.rows[index].text)
        }
        #expect(storeElapsed < baselineElapsed)
    }
}

extension TerminalGridBenchmarkTests {
    private static let fontSize: CGFloat = 12

    private struct RenderBenchmarkResult {
        var didRender = false
        var baselineResolutions = 0
        var cachedResolutions = 0
        var cachedEntries = 0
        var baselineElapsed = Duration.zero
        var cachedElapsed = Duration.zero
    }

    private static func drawUncached(
        store: TerminalGridStore,
        rows: Range<Int>,
        in context: GraphicsContext
    ) -> Int {
        let key = TerminalRowCacheKey(size: fontSize, environment: context.environment)
        let font = key.font
        for index in rows {
            let resolved = TerminalRowCache.resolve(
                store.row(at: index), font: font, cell: key.cell, in: context)
            TerminalRowCache.draw(resolved, at: index, cell: key.cell, in: context)
        }
        return rows.count
    }

    private static func verifyScrollAndResizeSteps(
        store: TerminalGridStore,
        cache: TerminalRowCache,
        in context: GraphicsContext
    ) {
        let rowTotal = store.rowCount
        let rows = 0..<rowTotal
        store.apply(
            GridDelta(
                scroll: .up(rows: 1),
                rows: [ChangedRow(index: UInt16(rowTotal - 1), row: Self.makeRow("scrolled-up"))],
                cursor: nil, scrolledBack: 0, scrollback: 100))
        cache.draw(store: store, visibleRows: rows, size: fontSize, in: context)
        #expect(cache.resolvedRowCount == rowTotal + 2)
        #expect(cache.cachedRowCount == rowTotal)

        store.apply(
            GridDelta(
                scroll: .down(rows: 2),
                rows: [
                    ChangedRow(index: 0, row: Self.makeRow("scrolled-down-0")),
                    ChangedRow(index: 1, row: Self.makeRow("scrolled-down-1")),
                ],
                cursor: nil, scrolledBack: 2, scrollback: 100))
        cache.draw(store: store, visibleRows: rows, size: fontSize, in: context)
        #expect(cache.resolvedRowCount == rowTotal + 4)
        #expect(cache.cachedRowCount == rowTotal)

        cache.draw(store: store, visibleRows: rows, size: 14, in: context)
        #expect(cache.resolvedRowCount == rowTotal * 2 + 4)
        #expect(cache.cachedRowCount == rowTotal)
    }

    @Test func cachedRowRenderSkipsUnchangedAndScrolledRows() {
        let rowTotal = 20
        let initialRows = (0..<rowTotal).map { Self.makeRow("row-\($0)") }
        let store = TerminalGridStore(
            TerminalGrid(
                width: Self.columns, rows: initialRows, cursor: nil, scrolledBack: 0,
                scrollback: 100, foreground: Rgb(red: 255, green: 255, blue: 255),
                background: Rgb(red: 0, green: 0, blue: 0)))
        let cache = TerminalRowCache()
        var didRender = false
        let renderer = ImageRenderer(
            content: Canvas { context, _ in
                didRender = true
                let rows = 0..<rowTotal
                cache.draw(store: store, visibleRows: rows, size: Self.fontSize, in: context)
                #expect(cache.resolvedRowCount == rowTotal)
                #expect(cache.cachedRowCount == rowTotal)

                cache.draw(store: store, visibleRows: rows, size: Self.fontSize, in: context)
                #expect(cache.resolvedRowCount == rowTotal)

                store.apply(
                    GridDelta(
                        scroll: nil, rows: [ChangedRow(index: 3, row: Self.makeRow("edited-3"))],
                        cursor: nil, scrolledBack: 0, scrollback: 100))
                cache.draw(store: store, visibleRows: rows, size: Self.fontSize, in: context)
                #expect(cache.resolvedRowCount == rowTotal + 1)
                #expect(cache.cachedRowCount == rowTotal)

                Self.verifyScrollAndResizeSteps(store: store, cache: cache, in: context)
            }
            .frame(width: 640, height: 640))
        _ = renderer.cgImage
        #expect(didRender)
    }

    @Test func cacheTracksVisibleRowsAndStoreAcrossCanvases() throws {
        let store = TerminalGridStore(Self.makeGrid())
        let cache = TerminalRowCache()

        func render(_ source: TerminalGridStore, _ rows: Range<Int>, locale: String = "en_US")
            throws
        {
            let renderer = ImageRenderer(
                content: Canvas { context, _ in
                    cache.draw(store: source, visibleRows: rows, size: Self.fontSize, in: context)
                }
                .environment(\.locale, Locale(identifier: locale))
                .frame(width: 640, height: 160))
            _ = try #require(renderer.cgImage)
        }

        try render(store, 0..<4)
        #expect(cache.resolvedRowCount == 4)
        try render(store, 1..<5)
        #expect(cache.resolvedRowCount == 5)
        #expect(cache.cachedRowCount == 4)

        let other = TerminalGridStore(Self.makeGrid())
        try render(other, 1..<5)
        #expect(cache.resolvedRowCount == 9)
        other.replace(with: Self.makeGrid())
        try render(other, 1..<5)
        #expect(cache.resolvedRowCount == 13)
        try render(other, 1..<5, locale: "ja_JP")
        #expect(cache.resolvedRowCount == 17)
        try render(other, 0..<0)
        #expect(cache.cachedRowCount == 0)
    }

    private static func measureRenderBenchmark(
        deltas: [GridDelta],
        visibleRows: Range<Int>,
        in context: GraphicsContext
    ) -> RenderBenchmarkResult {
        let clock = ContinuousClock()
        let cache = TerminalRowCache()
        var context = context
        context.translateBy(
            x: 0, y: -CGFloat(visibleRows.lowerBound) * TerminalFont.cell(fontSize).height)
        var result = RenderBenchmarkResult(didRender: true)
        let baselineStore = TerminalGridStore(Self.makeGrid())
        result.baselineElapsed = clock.measure {
            result.baselineResolutions += drawUncached(
                store: baselineStore, rows: visibleRows, in: context)
            for delta in deltas {
                baselineStore.apply(delta)
                result.baselineResolutions += drawUncached(
                    store: baselineStore, rows: visibleRows, in: context)
            }
        }
        let cachedStore = TerminalGridStore(Self.makeGrid())
        result.cachedElapsed = clock.measure {
            cache.draw(store: cachedStore, visibleRows: visibleRows, size: fontSize, in: context)
            for delta in deltas {
                cachedStore.apply(delta)
                cache.draw(
                    store: cachedStore, visibleRows: visibleRows, size: fontSize, in: context)
            }
        }
        result.cachedResolutions = cache.resolvedRowCount
        result.cachedEntries = cache.cachedRowCount
        return result
    }

    @Test func cachedRowRenderingOutperformsUncachedBaselineAcrossOneThousandDeltas() {
        let deltas = Self.makeDeltas()
        let visibleRows = (Self.rowCount - 40)..<Self.rowCount
        let expectedDeltaResolutions = deltas.filter { delta in
            delta.rows.contains { visibleRows.contains(Int($0.index)) }
        }.count
        var result = RenderBenchmarkResult()
        let renderer = ImageRenderer(
            content: Canvas { context, _ in
                result = Self.measureRenderBenchmark(
                    deltas: deltas, visibleRows: visibleRows, in: context)
            }
            .frame(width: 640, height: 640))
        _ = renderer.cgImage
        #expect(result.didRender)
        #expect(result.baselineResolutions == visibleRows.count * (Self.frameCount + 1))
        #expect(result.cachedResolutions == visibleRows.count + expectedDeltaResolutions)
        #expect(result.cachedResolutions < result.baselineResolutions)
        #expect(result.cachedEntries == visibleRows.count)
        #expect(result.cachedElapsed < result.baselineElapsed)
    }
}
