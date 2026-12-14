import LunePhone
import SwiftUI

private struct KeySpec {
    let face: String
    let accessibilityLabel: LocalizedStringKey
}

struct KeyBar: View {
    @Binding var ctrl: Bool
    @Binding var typing: Bool
    let press: (KeyName) -> Void
    let type: (String) -> Void

    private static let escapeKey = KeySpec(face: "esc", accessibilityLabel: "Escape")
    private static let tabKey = KeySpec(face: "tab", accessibilityLabel: "Tab")
    private static let controlKey = KeySpec(face: "ctrl", accessibilityLabel: "ctrl, Control")
    private static let symbols = [
        KeySpec(face: "/", accessibilityLabel: "Slash"),
        KeySpec(face: "-", accessibilityLabel: "Hyphen"),
        KeySpec(face: "|", accessibilityLabel: "Pipe"),
        KeySpec(face: "~", accessibilityLabel: "Tilde"),
    ]
    @ScaledMetric(relativeTo: .body) private var keyHeight: CGFloat = 36
    @ScaledMetric(relativeTo: .body) private var keyWidthMin: CGFloat = 40
    @ScaledMetric(relativeTo: .body) private var keyPadding: CGFloat = 10
    @ScaledMetric(relativeTo: .body) private var keyboardWidthMin: CGFloat = 48
    @ScaledMetric(relativeTo: .body) private var dividerHeight: CGFloat = 21.6

    var body: some View {
        HStack(spacing: 0) {
            ScrollView(.horizontal) {
                HStack(spacing: 0) {
                    key(KeyBar.escapeKey) { press(.escape) }
                    key(KeyBar.tabKey) { press(.tab) }
                    Button {
                        ctrl.toggle()
                    } label: {
                        keyFace(KeyBar.controlKey.face)
                            .foregroundStyle(ctrl ? Palette.ink : Palette.accent)
                            .background(
                                ctrl ? Palette.accent : .clear,
                                in: RoundedRectangle(cornerRadius: 8))
                    }
                    .accessibilityLabel(KeyBar.controlKey.accessibilityLabel)
                    .accessibilityInputLabels(["ctrl", "Control"])
                    .accessibilitySelected(ctrl)
                    arrow("Left", "arrow.left", .left)
                    arrow("Up", "arrow.up", .up)
                    arrow("Down", "arrow.down", .down)
                    arrow("Right", "arrow.right", .right)
                    ForEach(KeyBar.symbols, id: \.face) { symbol in
                        key(symbol) { type(symbol.face) }
                    }
                }
                .padding(.horizontal, 4)
            }
            .scrollIndicators(.hidden)
            Divider()
                .frame(height: dividerHeight)
            Button(
                typing ? "Hide the keyboard" : "Show the keyboard",
                systemImage: typing ? "keyboard.chevron.compact.down" : "keyboard"
            ) {
                typing.toggle()
            }
            .labelStyle(.iconOnly)
            .frame(minWidth: keyboardWidthMin, minHeight: keyHeight)
        }
        .buttonStyle(.borderless)
        .font(.system(.body, design: .monospaced))
        .padding(.vertical, 4)
        .background(Palette.surface)
    }

    private func key(_ spec: KeySpec, action: @escaping () -> Void) -> some View {
        Button(action: action) { keyFace(spec.face) }
            .accessibilityLabel(spec.accessibilityLabel)
    }

    private func arrow(_ label: LocalizedStringKey, _ systemImage: String, _ key: KeyName)
        -> some View
    {
        Button(label, systemImage: systemImage) { press(key) }
            .labelStyle(.iconOnly)
            .frame(minWidth: keyWidthMin, minHeight: keyHeight)
    }

    private func keyFace(_ label: String) -> some View {
        Text(label)
            .fixedSize()
            .padding(.horizontal, keyPadding)
            .frame(minWidth: keyWidthMin, minHeight: keyHeight)
    }
}
