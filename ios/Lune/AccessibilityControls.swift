import SwiftUI

struct PromptedTextField: View {
    let label: String
    @Binding var text: String
    let prompt: String?
    let axis: Axis

    init(_ label: String, text: Binding<String>, prompt: String? = nil, axis: Axis = .horizontal) {
        self.label = label
        self._text = text
        self.prompt = prompt
        self.axis = axis
    }

    var body: some View {
        TextField(label, text: $text, prompt: prompt.map { Text($0) }, axis: axis)
    }
}

struct LabeledProgressView: View {
    let label: String

    init(_ label: String) {
        self.label = label
    }

    var body: some View {
        ProgressView(label)
    }
}

extension View {
    func accessibilitySelected(_ isSelected: Bool) -> some View {
        accessibilityAddTraits(isSelected ? .isSelected : [])
    }
}
