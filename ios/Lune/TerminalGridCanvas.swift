import LunePhone
import SwiftUI

extension TerminalGrid {
    static func applyRows(_ delta: GridDelta, to rows: inout [Row], width: UInt16) {
        precondition(width > 0, "terminal width must be positive")
        precondition(!rows.isEmpty, "terminal rows must not be empty")
        precondition(
            delta.scrolledBack <= delta.scrollback,
            "delta scrolledBack exceeds scrollback")
        if let cursor = delta.cursor {
            precondition(
                rows.indices.contains(Int(cursor.row)),
                "delta cursor row out of bounds")
            precondition(
                cursor.column < width,
                "delta cursor column out of bounds")
        }
        let revealed: Range<Int>
        switch delta.scroll {
        case nil:
            revealed = 0..<0
        case .up(let count):
            let shift = Int(count)
            precondition(shift > 0 && shift < rows.count, "delta scroll out of bounds")
            for index in 0..<(rows.count - shift) {
                rows[index] = rows[index + shift]
            }
            revealed = (rows.count - shift)..<rows.count
        case .down(let count):
            let shift = Int(count)
            precondition(shift > 0 && shift < rows.count, "delta scroll out of bounds")
            for index in stride(from: rows.count - 1, through: shift, by: -1) {
                rows[index] = rows[index - shift]
            }
            revealed = 0..<shift
        }
        var seenRevealed = revealed.isEmpty ? [] : Array(repeating: false, count: revealed.count)
        var coveredRevealed = 0
        for changed in delta.rows {
            let index = Int(changed.index)
            precondition(
                rows.indices.contains(index),
                "delta row index out of bounds")
            if revealed.contains(index) {
                let offset = index - revealed.lowerBound
                precondition(!seenRevealed[offset], "delta updates revealed row twice")
                seenRevealed[offset] = true
                coveredRevealed += 1
            }
            rows[index] = changed.row
        }
        precondition(coveredRevealed == revealed.count, "delta missing revealed rows")
    }

    mutating func apply(_ delta: GridDelta) {
        Self.applyRows(delta, to: &rows, width: width)
        cursor = delta.cursor
        scrolledBack = delta.scrolledBack
        scrollback = delta.scrollback
    }
}

enum TerminalViewport {
    static let overscanRows = 4

    static func visibleRowRange(
        top: CGFloat,
        height: CGFloat,
        rowHeight: CGFloat,
        rowCount: Int,
        overscan: Int = overscanRows
    ) -> Range<Int> {
        precondition(overscan >= 0, "overscan rows must be non-negative")
        guard rowCount > 0 else { return 0..<0 }
        guard hasValidGeometry(top: top, height: height, rowHeight: rowHeight) else {
            return 0..<rowCount
        }
        let pad = CGFloat(overscan)
        let rawFirst = (top / rowHeight).rounded(.down) - pad
        let rawLast = ((top + height) / rowHeight).rounded(.up) + pad
        guard !rawFirst.isNaN, !rawLast.isNaN else {
            return 0..<rowCount
        }
        let lower = clampedRow(rawFirst, rowCount: rowCount)
        let upper = max(clampedRow(rawLast, rowCount: rowCount), lower)
        return lower..<upper
    }

    private static func hasValidGeometry(
        top: CGFloat,
        height: CGFloat,
        rowHeight: CGFloat
    ) -> Bool {
        rowHeight.isFinite && rowHeight > 0 && top.isFinite && height.isFinite && height > 0
    }

    private static func clampedRow(_ value: CGFloat, rowCount: Int) -> Int {
        if value <= 0 { return 0 }
        if value >= CGFloat(rowCount) { return rowCount }
        return Int(value)
    }
}

struct TerminalRowCacheKey: Equatable {
    let size: CGFloat
    let cell: CGSize
    let displayScale: CGFloat
    let colorScheme: ColorScheme
    let colorSchemeContrast: ColorSchemeContrast
    let legibilityWeight: LegibilityWeight?
    let layoutDirection: LayoutDirection
}

@MainActor
final class TerminalRowCache {
    struct CachedRun {
        let resolved: GraphicsContext.ResolvedText
        let textOffset: CGPoint
        let centered: Bool
        let backgroundRect: CGRect
        let background: Color?
    }

    struct CachedRow {
        let runs: [CachedRun]
    }

    private var key: TerminalRowCacheKey?
    private var rowsByVersion: [UInt64: CachedRow] = [:]
    private var liveVersionScratch: Set<UInt64> = []
    private var staleKeysScratch: [UInt64] = []
    private(set) var resolvedRowCount = 0

    var cachedRowCount: Int {
        rowsByVersion.count
    }

    static func styledText(for run: Run, font: Font) -> Text {
        var text = Text(run.text).font(font).foregroundStyle(Color(run.foreground))
        if run.bold { text = text.bold() }
        if run.italic { text = text.italic() }
        if run.underlined { text = text.underline() }
        if run.struck { text = text.strikethrough() }
        return text
    }

    func prepare(for nextKey: TerminalRowCacheKey) {
        guard key != nextKey else { return }
        rowsByVersion.removeAll(keepingCapacity: true)
        key = nextKey
    }

    func cachedRow(
        for row: Row,
        version: UInt64,
        font: Font,
        cell: CGSize,
        in context: GraphicsContext
    ) -> CachedRow {
        if let cached = rowsByVersion[version] {
            return cached
        }
        var cachedRuns: [CachedRun] = []
        cachedRuns.reserveCapacity(row.runs.count)
        for run in row.runs {
            let left = CGFloat(run.column) * cell.width
            let runWidth = CGFloat(run.width) * cell.width
            let backgroundRect = CGRect(x: left, y: 0, width: runWidth, height: cell.height)
            let centered = run.width == 2 && run.text.count == 1
            let textOffset =
                if centered {
                    CGPoint(x: left + runWidth / 2, y: cell.height / 2)
                } else {
                    CGPoint(x: left, y: 0)
                }
            let resolved = context.resolve(Self.styledText(for: run, font: font))
            cachedRuns.append(
                CachedRun(
                    resolved: resolved,
                    textOffset: textOffset,
                    centered: centered,
                    backgroundRect: backgroundRect,
                    background: run.background.map(Color.init)))
        }
        let cached = CachedRow(runs: cachedRuns)
        rowsByVersion[version] = cached
        resolvedRowCount += 1
        return cached
    }

    func evictStale(keeping liveVersions: [UInt64]) {
        guard !rowsByVersion.isEmpty else { return }
        liveVersionScratch.removeAll(keepingCapacity: true)
        for version in liveVersions {
            liveVersionScratch.insert(version)
        }
        staleKeysScratch.removeAll(keepingCapacity: true)
        for version in rowsByVersion.keys where !liveVersionScratch.contains(version) {
            staleKeysScratch.append(version)
        }
        for version in staleKeysScratch {
            rowsByVersion.removeValue(forKey: version)
        }
    }

    static func draw(
        _ row: CachedRow,
        at index: Int,
        cell: CGSize,
        in context: GraphicsContext
    ) {
        let top = CGFloat(index) * cell.height
        for run in row.runs {
            if let background = run.background {
                let place = run.backgroundRect.offsetBy(dx: 0, dy: top)
                context.fill(Path(place), with: .color(background))
            }
            let point = CGPoint(x: run.textOffset.x, y: top + run.textOffset.y)
            context.draw(
                run.resolved,
                at: point,
                anchor: run.centered ? .center : .topLeading)
        }
    }
}

struct GridCanvas: View {
    let store: TerminalGridStore
    let size: CGFloat
    let cell: CGSize
    let visibleRows: Range<Int>?

    @Environment(\.displayScale) private var displayScale
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.colorSchemeContrast) private var colorSchemeContrast
    @Environment(\.legibilityWeight) private var legibilityWeight
    @Environment(\.layoutDirection) private var layoutDirection
    @State private var cache = TerminalRowCache()

    init(
        store: TerminalGridStore,
        size: CGFloat,
        cell: CGSize,
        visibleRows: Range<Int>?
    ) {
        self.store = store
        self.size = size
        self.cell = cell
        self.visibleRows = visibleRows
    }

    var body: some View {
        let font = Font.system(size: size, design: .monospaced)
        let revision = store.revision
        let cacheKey = TerminalRowCacheKey(
            size: size,
            cell: cell,
            displayScale: displayScale,
            colorScheme: colorScheme,
            colorSchemeContrast: colorSchemeContrast,
            legibilityWeight: legibilityWeight,
            layoutDirection: layoutDirection)
        Canvas { context, _ in
            _ = revision
            cache.prepare(for: cacheKey)
            let drawn = store.clampedRows(for: visibleRows)
            for index in drawn {
                let row = store.row(at: index)
                let version = store.rowVersion(at: index)
                let cached = cache.cachedRow(
                    for: row, version: version, font: font, cell: cell, in: context)
                TerminalRowCache.draw(cached, at: index, cell: cell, in: context)
            }
            cache.evictStale(keeping: store.rowVersions)
            if let cursor = store.cursor {
                let cursorColor = Color(store.foreground)
                context.stroke(
                    cursorPath(cursor), with: .color(cursorColor.opacity(0.8)),
                    lineWidth: 1)
                if cursor.shape != .blockHollow {
                    context.fill(
                        cursorPath(cursor), with: .color(cursorColor.opacity(0.4)))
                }
            }
        }
        .frame(
            width: cell.width * CGFloat(store.width),
            height: cell.height * CGFloat(store.rowCount))
    }

    private func cursorPath(_ cursor: TerminalCursor) -> Path {
        let left = CGFloat(cursor.column) * cell.width
        let top = CGFloat(cursor.row) * cell.height
        let line = max(cell.height / 10, 1)
        switch cursor.shape {
        case .block, .blockHollow:
            return Path(CGRect(x: left, y: top, width: cell.width, height: cell.height))
        case .bar:
            return Path(CGRect(x: left, y: top, width: line, height: cell.height))
        case .underline:
            return Path(
                CGRect(x: left, y: top + cell.height - line, width: cell.width, height: line))
        }
    }
}
