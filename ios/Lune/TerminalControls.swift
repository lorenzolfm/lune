import LunePhone
import SwiftUI

struct TerminalControls: View {
    let grid: TerminalGrid
    @Binding var size: CGFloat
    let scroll: ((Int32) -> Void)?

    var body: some View {
        Menu("Terminal controls", systemImage: "ellipsis.circle") {
            Section("Text size") {
                Button("Larger", systemImage: "plus.magnifyingglass") {
                    size = TerminalFont.zoomedIn(from: size)
                }
                .disabled(size >= TerminalFont.largest)
                Button("Smaller", systemImage: "minus.magnifyingglass") {
                    size = TerminalFont.zoomedOut(from: size)
                }
                .disabled(size <= TerminalFont.smallest)
                Button("Readable", systemImage: "textformat.size") {
                    size = TerminalFont.readable
                }
                .disabled(size == TerminalFont.readable)
            }
            if let scroll {
                Section("Scrollback") {
                    Button("Page up", systemImage: "chevron.up") {
                        scroll(grid.halfPage)
                    }
                    .disabled(grid.scrolledBack >= grid.scrollback)
                    Button("Page down", systemImage: "chevron.down") {
                        scroll(-grid.halfPage)
                    }
                    .disabled(grid.scrolledBack == 0)
                    Button("Now", systemImage: "arrow.down.to.line") {
                        scroll(-Int32(clamping: grid.scrolledBack))
                    }
                    .disabled(grid.scrolledBack == 0)
                }
            }
        }
    }
}
