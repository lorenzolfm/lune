import SwiftUI

struct PromptedTextField: View {
    let label: LocalizedStringKey
    @Binding var text: String
    let prompt: LocalizedStringKey?
    let axis: Axis

    init(
        _ label: LocalizedStringKey, text: Binding<String>, prompt: LocalizedStringKey? = nil,
        axis: Axis = .horizontal
    ) {
        self.label = label
        self._text = text
        self.prompt = prompt
        self.axis = axis
    }

    var body: some View {
        TextField(label, text: $text, prompt: prompt.map { Text($0) }, axis: axis)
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
