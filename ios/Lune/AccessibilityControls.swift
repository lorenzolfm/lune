import SwiftUI
import UIKit

enum TextFieldPromptGround: Equatable {
    case surface
    case lifted

    var color: Color {
        switch self {
        case .surface:
            Palette.mute
        case .lifted:
            Self.liftedColor
        }
    }

    private static let liftedColor: Color = {
        let mute = UIColor(Palette.mute)
        let text = UIColor(Palette.text)
        return Color(
            uiColor: UIColor { traits in
                let base = mute.resolvedColor(with: traits)
                guard traits.userInterfaceStyle != .light,
                    traits.accessibilityContrast != .high
                else {
                    return base
                }
                return Self.blend(
                    base, toward: text.resolvedColor(with: traits), fraction: 0.25)
            }
        )
    }()

    nonisolated private static func blend(
        _ base: UIColor, toward target: UIColor, fraction: CGFloat
    ) -> UIColor {
        var baseRed: CGFloat = 0
        var baseGreen: CGFloat = 0
        var baseBlue: CGFloat = 0
        var baseAlpha: CGFloat = 0
        var targetRed: CGFloat = 0
        var targetGreen: CGFloat = 0
        var targetBlue: CGFloat = 0
        var targetAlpha: CGFloat = 0
        guard
            base.getRed(&baseRed, green: &baseGreen, blue: &baseBlue, alpha: &baseAlpha),
            target.getRed(&targetRed, green: &targetGreen, blue: &targetBlue, alpha: &targetAlpha)
        else {
            return base
        }
        return UIColor(
            red: baseRed + (targetRed - baseRed) * fraction,
            green: baseGreen + (targetGreen - baseGreen) * fraction,
            blue: baseBlue + (targetBlue - baseBlue) * fraction,
            alpha: baseAlpha + (targetAlpha - baseAlpha) * fraction
        )
    }
}

enum TextFieldPrompt {
    static func styled(_ prompt: LocalizedStringKey, on ground: TextFieldPromptGround) -> Text {
        Text(prompt).foregroundStyle(ground.color)
    }

    static func styled(_ prompt: String, on ground: TextFieldPromptGround) -> Text {
        Text(prompt).foregroundStyle(ground.color)
    }
}

struct PromptedTextField: View {
    let label: LocalizedStringKey
    @Binding var text: String
    let prompt: LocalizedStringKey?
    let axis: Axis
    let ground: TextFieldPromptGround

    init(
        _ label: LocalizedStringKey, text: Binding<String>, prompt: LocalizedStringKey? = nil,
        axis: Axis = .horizontal, ground: TextFieldPromptGround = .surface
    ) {
        self.label = label
        self._text = text
        self.prompt = prompt
        self.axis = axis
        self.ground = ground
    }

    var body: some View {
        TextField(
            label, text: $text, prompt: TextFieldPrompt.styled(prompt ?? label, on: ground),
            axis: axis
        )
        .accessibilityLabel(label)
    }
}

struct LabeledProgressView: View {
    let label: LocalizedStringKey

    init(_ label: LocalizedStringKey) {
        self.label = label
    }

    var body: some View {
        ProgressView {
            Text(label)
                .font(.caption)
                .foregroundStyle(Palette.mute)
                .multilineTextAlignment(.center)
                .fixedSize(horizontal: false, vertical: true)
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 12)
    }
}

struct DecorativeSpinner: View {
    let controlSize: ControlSize?
    let tint: Color?

    init(controlSize: ControlSize? = nil, tint: Color? = nil) {
        self.controlSize = controlSize
        self.tint = tint
    }

    var body: some View {
        spinner
            .accessibilityHidden(true)
    }

    @ViewBuilder
    private var spinner: some View {
        switch (controlSize, tint) {
        case (let size?, let color?):
            ProgressView()
                .controlSize(size)
                .tint(color)
        case (let size?, nil):
            ProgressView()
                .controlSize(size)
        case (nil, let color?):
            ProgressView()
                .tint(color)
        case (nil, nil):
            ProgressView()
        }
    }
}

struct AdaptiveLineLimit: ViewModifier {
    let standard: Int
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize

    init(standard: Int) {
        precondition(standard > 0, "a line limit must leave room for a line")
        self.standard = standard
    }

    static func resolved(_ standard: Int, for size: DynamicTypeSize) -> Int? {
        size.isAccessibilitySize ? nil : standard
    }

    func body(content: Content) -> some View {
        content.lineLimit(Self.resolved(standard, for: dynamicTypeSize))
    }
}

extension View {
    func accessibilitySelected(_ isSelected: Bool) -> some View {
        accessibilityAddTraits(isSelected ? .isSelected : [])
    }

    func adaptiveLineLimit(_ standard: Int) -> some View {
        modifier(AdaptiveLineLimit(standard: standard))
    }

    func disabledWithoutOpeningRow(_ isDisabled: Bool) -> some View {
        disabled(isDisabled)
            .overlay {
                if isDisabled {
                    Color.clear
                        .contentShape(Rectangle())
                        .gesture(TapGesture())
                        .accessibilityHidden(true)
                }
            }
    }
}
