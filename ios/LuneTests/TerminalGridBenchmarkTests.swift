import Foundation
import LunePhone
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
