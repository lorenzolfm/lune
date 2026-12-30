import SwiftUI
import UIKit

enum TextFieldPromptGround: Equatable {
    case surface
    case lifted

    private static let liftedDarkBlendFraction: CGFloat = 0.25

    var backgroundColor: Color {
        switch self {
        case .surface:
            Palette.surface
        case .lifted:
            Palette.lifted
        }
    }

    var promptColor: Color {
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
                if Self.needsLiftedDarkBlend(for: traits) {
                    return Self.blend(
                        base,
                        toward: text.resolvedColor(with: traits),
                        fraction: Self.liftedDarkBlendFraction)
                }
                return base
            }
        )
    }()

    nonisolated private static func needsLiftedDarkBlend(for traits: UITraitCollection) -> Bool {
        let isLight = traits.userInterfaceStyle == .light
        let isHighContrast = traits.accessibilityContrast == .high
        return !isLight && !isHighContrast
    }

    nonisolated private static func blend(
        _ base: UIColor, toward target: UIColor, fraction: CGFloat
    ) -> UIColor {
        precondition(fraction.isFinite, "prompt blend fraction must be finite")
        precondition((0...1).contains(fraction), "prompt blend fraction must stay within 0...1")
        var baseRed: CGFloat = 0
        var baseGreen: CGFloat = 0
        var baseBlue: CGFloat = 0
        var baseAlpha: CGFloat = 0
        var targetRed: CGFloat = 0
        var targetGreen: CGFloat = 0
        var targetBlue: CGFloat = 0
        var targetAlpha: CGFloat = 0
        let hasBaseRGBA = base.getRed(
            &baseRed, green: &baseGreen, blue: &baseBlue, alpha: &baseAlpha)
        let hasTargetRGBA = target.getRed(
            &targetRed, green: &targetGreen, blue: &targetBlue, alpha: &targetAlpha)
        precondition(hasBaseRGBA, "prompt base color must resolve in RGB space")
        precondition(hasTargetRGBA, "prompt target color must resolve in RGB space")
        let red = baseRed + (targetRed - baseRed) * fraction
        let green = baseGreen + (targetGreen - baseGreen) * fraction
        let blue = baseBlue + (targetBlue - baseBlue) * fraction
        let alpha = baseAlpha + (targetAlpha - baseAlpha) * fraction
        assert(red.isFinite, "blended prompt red channel must be finite")
        assert(green.isFinite, "blended prompt green channel must be finite")
        assert(blue.isFinite, "blended prompt blue channel must be finite")
        assert((0...1).contains(alpha), "blended prompt alpha must stay within 0...1")
        return UIColor(red: red, green: green, blue: blue, alpha: alpha)
    }
}

enum TextFieldPrompt {
    static func styled(_ prompt: LocalizedStringKey, on ground: TextFieldPromptGround) -> Text {
        Text(prompt).foregroundStyle(ground.promptColor)
    }

    static func styled(verbatim prompt: String, on ground: TextFieldPromptGround) -> Text {
        Text(verbatim: prompt).foregroundStyle(ground.promptColor)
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

struct TouchTargetButton<Content: View>: View {
    let role: ButtonRole?
    let expandedAlignment: HorizontalAlignment?
    let action: () -> Void
    let label: Content

    init(
        role: ButtonRole? = nil,
        expandedAlignment: HorizontalAlignment? = nil,
        action: @escaping () -> Void,
        @ViewBuilder label: () -> Content
    ) {
        self.role = role
        self.expandedAlignment = expandedAlignment
        self.action = action
        self.label = label()
    }

    var body: some View {
        Button(role: role, action: action) {
            if let expandedAlignment {
                label
                    .frame(
                        minWidth: Palette.Spacing.touchTarget,
                        maxWidth: .infinity,
                        minHeight: Palette.Spacing.touchTarget,
                        alignment: Alignment(horizontal: expandedAlignment, vertical: .center)
                    )
                    .contentShape(Rectangle())
            } else {
                label
                    .touchTarget()
            }
        }
    }
}

extension TouchTargetButton where Content == Text {
    init(
        _ titleKey: LocalizedStringKey,
        role: ButtonRole? = nil,
        expandedAlignment: HorizontalAlignment? = nil,
        action: @escaping () -> Void
    ) {
        self.init(role: role, expandedAlignment: expandedAlignment, action: action) {
            Text(titleKey)
        }
    }
}

extension TouchTargetButton where Content == Label<Text, Image> {
    init(
        _ titleKey: LocalizedStringKey,
        systemImage: String,
        role: ButtonRole? = nil,
        expandedAlignment: HorizontalAlignment? = nil,
        action: @escaping () -> Void
    ) {
        precondition(!systemImage.isEmpty, "system image name must not be empty")
        self.init(role: role, expandedAlignment: expandedAlignment, action: action) {
            Label(titleKey, systemImage: systemImage)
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
