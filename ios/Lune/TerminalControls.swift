import LunePhone
import SwiftUI

struct TerminalControls: View {
    let grid: TerminalGrid
    @Binding var manualSize: CGFloat?
    let readableSize: CGFloat
    let scroll: ((Int32) -> Void)?

    private var largest: CGFloat {
        TerminalFont.largest(for: readableSize)
    }

    private var size: CGFloat {
        TerminalFont.clamped(manualSize ?? readableSize, upTo: largest)
    }

    var body: some View {
        Menu("Terminal controls", systemImage: "ellipsis.circle") {
            Section("Text size") {
                Button("Larger", systemImage: "plus.magnifyingglass") {
                    manualSize = TerminalFont.zoomedIn(from: size, upTo: largest)
                }
                .disabled(size >= largest)
                Button("Smaller", systemImage: "minus.magnifyingglass") {
                    manualSize = TerminalFont.zoomedOut(from: size, upTo: largest)
                }
                .disabled(size <= TerminalFont.smallest)
                Button("Readable", systemImage: "textformat.size") {
                    manualSize = nil
                }
                .disabled(manualSize == nil)
            }
            if let scroll {
                Section("Scrollback") {
                    Button("Page up", systemImage: "chevron.up") {
                        scroll(grid.halfPage)
                    }
                    .disabled(grid.atOldest)
                    Button("Page down", systemImage: "chevron.down") {
                        scroll(-grid.halfPage)
                    }
                    .disabled(grid.scrolledBack == 0)
                    Button("Now", systemImage: "arrow.down.to.line") {
                        scroll(grid.toNow)
                    }
                    .disabled(grid.scrolledBack == 0)
                }
            }
        }
    }
}
