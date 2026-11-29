import LunePhone
import SwiftUI

enum Palette {
    private static let moon = moonlight()
    static let ink = Color(moon.ink)
    static let text = Color(moon.text)
    static let surface = Color(moon.surface)
    static let lifted = Color(moon.lifted)
    static let red = Color(moon.red)
    static let green = Color(moon.green)
    static let cyan = Color(moon.cyan)
    static let mauve = Color(moon.mauve)
    static let mute = Color(moon.mute)
    static let accent = Color(moon.accent)

    static func flow(_ kind: FlowBadgeKind) -> Color {
        switch kind {
        case .running: cyan
        case .waitingInteractive: accent
        case .confirmMerge, .readyToMerge: green
        case .paused: red
        case .merged: mauve
        }
    }
}

struct MoonList<Content: View>: View {
    @ViewBuilder let content: Content

    var body: some View {
        List {
            Group { content }.listRowBackground(Palette.surface)
        }
        .moonlit()
    }
}

extension View {
    func moonlit() -> some View {
        frame(maxWidth: .infinity, maxHeight: .infinity)
            .scrollContentBackground(.hidden)
            .background(Palette.ink.ignoresSafeArea())
    }
}

extension Color {
    init(_ rgb: Rgb) {
        self.init(
            red: Double(rgb.red) / 255, green: Double(rgb.green) / 255,
            blue: Double(rgb.blue) / 255)
    }
}
