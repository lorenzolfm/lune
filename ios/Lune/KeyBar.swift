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
    private static let keyHeight: CGFloat = 36
    private static let keyWidthMin: CGFloat = 40
    private static let keyPadding: CGFloat = 10
    private static let keyboardWidthMin: CGFloat = 48
    private static let dividerHeight = keyHeight * 0.6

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
                .frame(height: KeyBar.dividerHeight)
            Button(
                typing ? "Hide the keyboard" : "Show the keyboard",
                systemImage: typing ? "keyboard.chevron.compact.down" : "keyboard"
            ) {
                typing.toggle()
            }
            .labelStyle(.iconOnly)
            .frame(minWidth: KeyBar.keyboardWidthMin, minHeight: KeyBar.keyHeight)
        }
        .buttonStyle(.borderless)
        .font(.system(.body, design: .monospaced))
        .dynamicTypeSize(...DynamicTypeSize.xLarge)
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
            .frame(minWidth: KeyBar.keyWidthMin, minHeight: KeyBar.keyHeight)
    }

    private func keyFace(_ label: String) -> some View {
        Text(label)
            .fixedSize()
            .padding(.horizontal, KeyBar.keyPadding)
            .frame(minWidth: KeyBar.keyWidthMin, minHeight: KeyBar.keyHeight)
    }
}
