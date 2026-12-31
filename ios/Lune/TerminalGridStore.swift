import LunePhone
import Observation

@Observable
@MainActor
final class TerminalGridStore {
    @ObservationIgnored private var rows: [Row]
    @ObservationIgnored private(set) var rowVersions: [UInt64]
    @ObservationIgnored private var nextRowVersion: UInt64

    private(set) var revision: UInt64 = 0
    private(set) var cursor: TerminalCursor?
    private(set) var hasCursor: Bool
    private(set) var scrolledBack: UInt32
    private(set) var scrollback: UInt32
    private(set) var isScrolledBack: Bool
    private(set) var atOldest: Bool
    private(set) var width: UInt16
    private(set) var rowCount: Int
    private(set) var foreground: Rgb
    private(set) var background: Rgb

    init(_ grid: TerminalGrid) {
        Self.validate(grid)
        var initialNextVersion: UInt64 = 1
        self.rows = grid.rows
        self.rowVersions = Self.freshRowVersions(
            count: grid.rows.count, next: &initialNextVersion)
        self.nextRowVersion = initialNextVersion
        self.cursor = grid.cursor
        self.hasCursor = grid.cursor != nil
        self.scrolledBack = grid.scrolledBack
        self.scrollback = grid.scrollback
        self.isScrolledBack = grid.scrolledBack > 0
        self.atOldest = grid.scrolledBack == grid.scrollback
        self.width = grid.width
        self.rowCount = grid.rows.count
        self.foreground = grid.foreground
        self.background = grid.background
        assertInvariants()
    }

    var halfPage: Int32 {
        precondition(rowCount > 0, "terminal grid must have at least one row")
        return Int32(clamping: max(rowCount / 2, 1))
    }

    var toNow: Int32 {
        -Int32(clamping: scrolledBack)
    }

    func apply(_ delta: GridDelta) {
        TerminalGrid.applyRows(delta, to: &rows, width: width)
        applyRowVersions(delta)
        updateCursor(delta.cursor)
        updateScrollback(scrolledBack: delta.scrolledBack, scrollback: delta.scrollback)
        revision &+= 1
        assertInvariants()
    }

    func replace(with next: TerminalGrid) {
        Self.validate(next)
        rows = next.rows
        rowVersions = Self.freshRowVersions(count: next.rows.count, next: &nextRowVersion)
        updateCursor(next.cursor)
        updateScrollback(scrolledBack: next.scrolledBack, scrollback: next.scrollback)
        if width != next.width { width = next.width }
        if rowCount != next.rows.count { rowCount = next.rows.count }
        if foreground != next.foreground { foreground = next.foreground }
        if background != next.background { background = next.background }
        revision &+= 1
        assertInvariants()
    }

    func row(at index: Int) -> Row {
        precondition(rows.indices.contains(index), "terminal row index out of bounds")
        return rows[index]
    }

    func rowVersion(at index: Int) -> UInt64 {
        precondition(
            rowVersions.indices.contains(index),
            "terminal row version index out of bounds")
        return rowVersions[index]
    }

    func drawnRows(for visibleRows: Range<Int>?) -> Range<Int> {
        _ = revision
        return clampedRows(for: visibleRows)
    }

    func clampedRows(for visibleRows: Range<Int>?) -> Range<Int> {
        let count = rows.count
        guard let visibleRows else { return 0..<count }
        let lower = min(max(visibleRows.lowerBound, 0), count)
        let upper = min(max(visibleRows.upperBound, lower), count)
        precondition(lower >= 0, "clamped lower row bound must be non-negative")
        precondition(lower <= upper, "clamped row bounds must be ordered")
        precondition(upper <= count, "clamped upper row bound must not exceed row count")
        return lower..<upper
    }

    func spokenLine(at index: Int) -> String {
        precondition(rows.indices.contains(index), "spoken terminal row index out of bounds")
        let text = rows[index].text
        let line = text.isEmpty ? "Blank line" : text
        guard let cursor, Int(cursor.row) == index else { return line }
        return "\(line), cursor at column \(Int(cursor.column) + 1)"
    }

    func withRowsUnsafeBufferPointer<Result>(
        _ body: (UnsafeBufferPointer<Row>) -> Result
    ) -> Result {
        rows.withUnsafeBufferPointer(body)
    }

    private func applyRowVersions(_ delta: GridDelta) {
        switch delta.scroll {
        case nil:
            break
        case .up(let count):
            let shift = Int(count)
            for index in 0..<(rowVersions.count - shift) {
                rowVersions[index] = rowVersions[index + shift]
            }
        case .down(let count):
            let shift = Int(count)
            for index in stride(from: rowVersions.count - 1, through: shift, by: -1) {
                rowVersions[index] = rowVersions[index - shift]
            }
        }
        for changed in delta.rows {
            rowVersions[Int(changed.index)] = allocateRowVersion()
        }
    }

    private func allocateRowVersion() -> UInt64 {
        let version = nextRowVersion
        nextRowVersion &+= 1
        return version
    }

    private static func freshRowVersions(count: Int, next: inout UInt64) -> [UInt64] {
        var versions: [UInt64] = []
        versions.reserveCapacity(count)
        for _ in 0..<count {
            versions.append(next)
            next &+= 1
        }
        return versions
    }

    private func updateCursor(_ next: TerminalCursor?) {
        if cursor != next { cursor = next }
        let nextHasCursor = next != nil
        if hasCursor != nextHasCursor { hasCursor = nextHasCursor }
    }

    private func updateScrollback(
        scrolledBack nextScrolledBack: UInt32,
        scrollback nextScrollback: UInt32
    ) {
        precondition(nextScrolledBack <= nextScrollback, "scrolledBack exceeds scrollback")
        if scrolledBack != nextScrolledBack { scrolledBack = nextScrolledBack }
        if scrollback != nextScrollback { scrollback = nextScrollback }
        let nextIsScrolledBack = nextScrolledBack > 0
        if isScrolledBack != nextIsScrolledBack { isScrolledBack = nextIsScrolledBack }
        let nextAtOldest = nextScrolledBack == nextScrollback
        if atOldest != nextAtOldest { atOldest = nextAtOldest }
    }

    private func assertInvariants() {
        assert(width > 0, "terminal width must be positive")
        assert(!rows.isEmpty, "terminal rows must not be empty")
        assert(rowCount == rows.count, "terminal rowCount must match rows.count")
        assert(
            rowVersions.count == rows.count,
            "terminal rowVersions count must match rows.count")
        assert(scrolledBack <= scrollback, "terminal scrolledBack must not exceed scrollback")
        assert(isScrolledBack == (scrolledBack > 0), "isScrolledBack must match scrolledBack")
        assert(atOldest == (scrolledBack == scrollback), "atOldest must match scrollback bounds")
        assert(hasCursor == (cursor != nil), "hasCursor must match cursor presence")
        if let cursor {
            assert(rows.indices.contains(Int(cursor.row)), "terminal cursor row out of bounds")
            assert(cursor.column < width, "terminal cursor column out of bounds")
        }
    }

    private static func validate(_ grid: TerminalGrid) {
        precondition(grid.width > 0, "terminal width must be positive")
        precondition(!grid.rows.isEmpty, "terminal rows must not be empty")
        precondition(
            grid.scrolledBack <= grid.scrollback,
            "terminal scrolledBack exceeds scrollback")
        if let cursor = grid.cursor {
            precondition(
                grid.rows.indices.contains(Int(cursor.row)),
                "terminal cursor row out of bounds")
            precondition(
                cursor.column < grid.width,
                "terminal cursor column out of bounds")
        }
    }
}
