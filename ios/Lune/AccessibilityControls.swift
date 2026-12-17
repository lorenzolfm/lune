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
        VStack(spacing: 8) {
            ProgressView()
                .accessibilityHidden(true)
            Text(label)
                .font(.caption)
                .foregroundStyle(Palette.mute)
                .multilineTextAlignment(.center)
                .fixedSize(horizontal: false, vertical: true)
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 12)
        .accessibilityElement(children: .combine)
    }
}

extension View {
    func accessibilitySelected(_ isSelected: Bool) -> some View {
        accessibilityAddTraits(isSelected ? .isSelected : [])
    }
}
