import LunePhone
import SwiftUI

struct TerminalControls: View {
    let grid: TerminalGrid
    let font: TerminalFont
    @Binding var textSize: TerminalTextSize
    let scroll: ((Int32) -> Void)?
    let paste: (() -> Void)?

    var body: some View {
        Menu("Terminal controls", systemImage: "ellipsis.circle") {
            Section("Text size") {
                Button("Larger", systemImage: "plus.magnifyingglass") {
                    textSize = font.zoomedIn(from: textSize)
                }
                .disabled(!font.canZoomIn(from: textSize))
                Button("Smaller", systemImage: "minus.magnifyingglass") {
                    textSize = font.zoomedOut(from: textSize)
                }
                .disabled(!font.canZoomOut(from: textSize))
                Button("Readable", systemImage: "textformat.size") {
                    textSize = .automatic
                }
                .disabled(textSize.isAutomatic)
            }
            if let paste {
                Section {
                    Button("Paste", systemImage: "doc.on.clipboard", action: paste)
                }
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
