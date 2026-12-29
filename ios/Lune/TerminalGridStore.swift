import LunePhone
import Observation

@Observable
@MainActor
final class TerminalGridStore {
    @ObservationIgnored private var grid: TerminalGrid

    private(set) var revision: UInt64 = 0
    private(set) var cursor: TerminalCursor?
    private(set) var scrolledBack: UInt32
    private(set) var scrollback: UInt32
    private(set) var width: UInt16
    private(set) var rowCount: Int
    private(set) var foreground: Rgb
    private(set) var background: Rgb

    init(_ grid: TerminalGrid) {
        self.grid = grid
        self.cursor = grid.cursor
        self.scrolledBack = grid.scrolledBack
        self.scrollback = grid.scrollback
        self.width = grid.width
        self.rowCount = grid.rows.count
        self.foreground = grid.foreground
        self.background = grid.background
    }

    var halfPage: Int32 {
        Int32(clamping: max(rowCount / 2, 1))
    }

    var toNow: Int32 {
        -Int32(clamping: scrolledBack)
    }

    var atOldest: Bool {
        scrolledBack >= scrollback
    }

    func apply(_ delta: GridDelta) {
        grid.apply(delta)
        syncMetadata()
        revision &+= 1
    }

    func replace(with next: TerminalGrid) {
        grid = next
        syncMetadata()
        revision &+= 1
    }

    func row(at index: Int) -> Row {
        grid.rows[index]
    }

    func drawnRows(for visibleRows: Range<Int>?) -> Range<Int> {
        _ = revision
        let count = rowCount
        guard let visibleRows else { return 0..<count }
        let lower = min(max(visibleRows.lowerBound, 0), count)
        let upper = min(max(visibleRows.upperBound, lower), count)
        return lower..<upper
    }

    func spokenLine(at index: Int) -> String {
        let text = grid.rows[index].text
        let line = text.isEmpty ? "Blank line" : text
        guard let cursor, Int(cursor.row) == index else { return line }
        return "\(line), cursor at column \(Int(cursor.column) + 1)"
    }

    func withRowsUnsafeBufferPointer<Result>(
        _ body: (UnsafeBufferPointer<Row>) -> Result
    ) -> Result {
        grid.rows.withUnsafeBufferPointer(body)
    }

    private func syncMetadata() {
        if cursor != grid.cursor { cursor = grid.cursor }
        if scrolledBack != grid.scrolledBack { scrolledBack = grid.scrolledBack }
        if scrollback != grid.scrollback { scrollback = grid.scrollback }
        if width != grid.width { width = grid.width }
        if rowCount != grid.rows.count { rowCount = grid.rows.count }
        if foreground != grid.foreground { foreground = grid.foreground }
        if background != grid.background { background = grid.background }
    }
}
