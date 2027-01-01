import LunePhone
import SwiftUI

extension TerminalGrid {
    static func applyRows<Element>(
        _ delta: GridDelta, to rows: inout [Element], width: UInt16,
        makeRow: (Row) -> Element
    ) {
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
            rows[index] = makeRow(changed.row)
        }
        precondition(coveredRevealed == revealed.count, "delta missing revealed rows")
    }

    mutating func apply(_ delta: GridDelta) {
        Self.applyRows(delta, to: &rows, width: width) { $0 }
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
    let locale: Locale

    init(size: CGFloat, environment: EnvironmentValues) {
        self.size = size
        cell = TerminalFont.cell(size)
        displayScale = environment.displayScale
        colorScheme = environment.colorScheme
        colorSchemeContrast = environment.colorSchemeContrast
        legibilityWeight = environment.legibilityWeight
        layoutDirection = environment.layoutDirection
        locale = environment.locale
    }

    var font: Font { .system(size: size, design: .monospaced) }
}

@MainActor
final class TerminalRowCache {
    struct CachedRun {
        let resolved: GraphicsContext.ResolvedText
        let textOffset: CGPoint
        let anchor: UnitPoint
        let backgroundRect: CGRect
        let background: Color?
    }

    struct CachedRow {
        let runs: [CachedRun]
    }

    private weak var source: TerminalGridStore?
    private var key: TerminalRowCacheKey?
    private var rowsByVersion: [UInt64: CachedRow] = [:]
    private var nextRows: [UInt64: CachedRow] = [:]
    private(set) var resolvedRowCount = 0

    var cachedRowCount: Int {
        rowsByVersion.count
    }

    private static func styledText(for run: Run, font: Font) -> Text {
        var text = Text(run.text).font(font).foregroundStyle(Color(run.foreground))
        if run.bold { text = text.bold() }
        if run.italic { text = text.italic() }
        if run.underlined { text = text.underline() }
        if run.struck { text = text.strikethrough() }
        return text
    }

    func draw(
        store: TerminalGridStore,
        visibleRows: Range<Int>?,
        size: CGFloat,
        in context: GraphicsContext
    ) {
        let key = TerminalRowCacheKey(size: size, environment: context.environment)
        if source !== store || self.key != key {
            rowsByVersion.removeAll(keepingCapacity: true)
            source = store
            self.key = key
        }

        let drawn = store.clampedRows(for: visibleRows)
        let font = key.font
        assert(nextRows.isEmpty)
        nextRows.reserveCapacity(drawn.count)
        for index in drawn {
            let entry = store.versionedRow(at: index)
            let cached: CachedRow
            if let hit = rowsByVersion[entry.version] {
                cached = hit
            } else {
                cached = Self.resolve(entry.row, font: font, cell: key.cell, in: context)
                resolvedRowCount += 1
            }
            nextRows[entry.version] = cached
            Self.draw(cached, at: index, cell: key.cell, in: context)
        }
        swap(&rowsByVersion, &nextRows)
        nextRows.removeAll(keepingCapacity: true)
        assert(rowsByVersion.count == drawn.count, "each drawn row needs a unique version")
    }

    static func resolve(
        _ row: Row,
        font: Font,
        cell: CGSize,
        in context: GraphicsContext
    ) -> CachedRow {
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
                    anchor: centered ? .center : .topLeading,
                    backgroundRect: backgroundRect,
                    background: run.background.map(Color.init)))
        }
        return CachedRow(runs: cachedRuns)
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
            context.draw(run.resolved, at: point, anchor: run.anchor)
        }
    }
}

struct GridCanvas: View {
    let store: TerminalGridStore
    let size: CGFloat
    let cell: CGSize
    let visibleRows: Range<Int>?

    @State private var cache = TerminalRowCache()

    init(
        store: TerminalGridStore,
        size: CGFloat,
        visibleRows: Range<Int>?
    ) {
        self.store = store
        self.size = size
        self.cell = TerminalFont.cell(size)
        self.visibleRows = visibleRows
    }

    var body: some View {
        let revision = store.revision
        Canvas { context, _ in
            _ = revision
            cache.draw(store: store, visibleRows: visibleRows, size: size, in: context)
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
