import LunePhone
import SwiftUI
import UIKit

enum Palette {
    enum Typography {
        static let rowTitle: Font = .headline
        static let rowSubtitle: Font = .subheadline
        static let metadata: Font = .caption
        static let badge: Font = .caption.weight(.semibold)
        static let monoLog: Font = .system(.footnote, design: .monospaced)
    }

    enum Spacing {
        static let rowStack: CGFloat = 2
        static let detailStack: CGFloat = 4
        static let inline: CGFloat = 6
        static let chipHorizontal: CGFloat = 6
        static let chipVertical: CGFloat = 2
        static let chipCornerRadius: CGFloat = 8
        static let touchTarget: CGFloat = 44
    }

    nonisolated private static func theme(_ traits: UITraitCollection) -> Moonlight {
        moonlight(
            scheme: traits.userInterfaceStyle == .light ? .light : .dark,
            contrast: traits.accessibilityContrast == .high ? .increased : .standard
        )
    }

    nonisolated private static func adapting(
        _ pick: @escaping @Sendable (Moonlight) -> Rgb
    ) -> Color {
        Color(uiColor: UIColor { traits in UIColor(pick(theme(traits))) })
    }

    static let ink = adapting(\.ink)
    static let text = adapting(\.text)
    static let surface = adapting(\.surface)
    static let lifted = adapting(\.lifted)
    static let textOnLifted = adapting(\.text)
    static let red = adapting(\.red)
    static let green = adapting(\.green)
    static let yellow = adapting(\.yellow)
    static let blue = adapting(\.blue)
    static let mauve = adapting(\.mauve)
    static let cyan = adapting(\.cyan)
    static let peach = adapting(\.peach)
    static let mute = adapting(\.mute)
    static let rule = adapting(\.rule)
    static let edge = adapting(\.edge)
    static let accent = adapting(\.accent)
    static let fillAccent = adapting(\.fillAccent)
    static let fillBlue = adapting(\.fillBlue)
    static let fillRed = adapting(\.fillRed)
    static let fillMute = adapting(\.fillMute)
    static let border = adapting(\.border)

    static func hue(_ hue: MoonlightHue) -> Color {
        switch hue {
        case .red: red
        case .green: green
        case .yellow: yellow
        case .blue: blue
        case .mauve: mauve
        case .cyan: cyan
        case .peach: peach
        case .mute: mute
        case .accent: accent
        }
    }

    static func flow(_ state: FlowState) -> Color {
        hue(flowHue(state: state))
    }

    static func status(waits: Bool) -> Color {
        waits ? accent : mute
    }
}

struct MoonList<Content: View>: View {
    @ViewBuilder let content: Content

    var body: some View {
        List {
            Group { content }
                .listRowBackground(Palette.surface)
                .listRowInsets(EdgeInsets(top: 14, leading: 16, bottom: 14, trailing: 16))
        }
        .moonlit()
    }
}

private struct ProminentAction: ViewModifier {
    @Environment(\.isEnabled) private var isEnabled

    func body(content: Content) -> some View {
        content
            .buttonStyle(.borderedProminent)
            .tint(isEnabled ? Palette.fillAccent : Palette.accent)
            .foregroundStyle(isEnabled ? Color.white : Palette.text)
    }
}

extension View {
    func moonlit() -> some View {
        frame(maxWidth: .infinity, maxHeight: .infinity)
            .scrollContentBackground(.hidden)
            .background(Palette.ink.ignoresSafeArea())
    }

    func touchTarget() -> some View {
        frame(minWidth: Palette.Spacing.touchTarget, minHeight: Palette.Spacing.touchTarget)
            .contentShape(Rectangle())
    }

    func prominentAction() -> some View {
        modifier(ProminentAction())
    }

    func controlBorder(cornerRadius: CGFloat, selected: Bool) -> some View {
        overlay {
            RoundedRectangle(cornerRadius: cornerRadius)
                .strokeBorder(
                    selected ? Palette.accent : Palette.border,
                    lineWidth: selected ? 1.5 : 1
                )
        }
    }
}

extension Color {
    init(_ rgb: Rgb) {
        self.init(
            red: Double(rgb.red) / 255, green: Double(rgb.green) / 255,
            blue: Double(rgb.blue) / 255)
    }
}

extension UIColor {
    nonisolated convenience init(_ rgb: Rgb) {
        self.init(
            red: CGFloat(rgb.red) / 255, green: CGFloat(rgb.green) / 255,
            blue: CGFloat(rgb.blue) / 255, alpha: 1)
    }
}
