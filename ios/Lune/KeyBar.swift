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
    private static let keyHeightMin: CGFloat = Palette.Spacing.touchTarget
    private static let keyHeightMax: CGFloat = 64
    private static let keyWidthMin: CGFloat = Palette.Spacing.touchTarget
    private static let keyWidthMax: CGFloat = 64
    private static let keyPaddingMin: CGFloat = 10
    private static let keyPaddingMax: CGFloat = 16
    private static let keyboardWidthMin: CGFloat = 48
    private static let keyboardWidthMax: CGFloat = 72
    private static let dividerRatio: CGFloat = 0.6

    @ScaledMetric(relativeTo: .body) private var scaledKeyHeight: CGFloat = KeyBar.keyHeightMin
    @ScaledMetric(relativeTo: .body) private var scaledKeyWidth: CGFloat = KeyBar.keyWidthMin
    @ScaledMetric(relativeTo: .body) private var scaledKeyPadding: CGFloat = KeyBar.keyPaddingMin
    @ScaledMetric(relativeTo: .body) private var scaledKeyboardWidth: CGFloat =
        KeyBar.keyboardWidthMin
    @State private var sensory = SensoryCue()

    private var keyHeight: CGFloat {
        KeyBar.bounded(scaledKeyHeight, from: KeyBar.keyHeightMin, to: KeyBar.keyHeightMax)
    }

    private var keyWidth: CGFloat {
        KeyBar.bounded(scaledKeyWidth, from: KeyBar.keyWidthMin, to: KeyBar.keyWidthMax)
    }

    private var keyPadding: CGFloat {
        KeyBar.bounded(scaledKeyPadding, from: KeyBar.keyPaddingMin, to: KeyBar.keyPaddingMax)
    }

    private var keyboardWidth: CGFloat {
        KeyBar.bounded(
            scaledKeyboardWidth, from: KeyBar.keyboardWidthMin, to: KeyBar.keyboardWidthMax)
    }

    private var dividerHeight: CGFloat {
        keyHeight * KeyBar.dividerRatio
    }

    private static func bounded(_ value: CGFloat, from lower: CGFloat, to upper: CGFloat)
        -> CGFloat
    {
        precondition(lower.isFinite, "key metric lower bound must be finite")
        precondition(upper.isFinite, "key metric upper bound must be finite")
        precondition(lower <= upper, "key metric lower bound exceeds upper bound")
        guard value.isFinite else { return lower }
        return min(max(value, lower), upper)
    }

    var body: some View {
        HStack(spacing: 0) {
            ScrollView(.horizontal) {
                HStack(spacing: 0) {
                    key(KeyBar.escapeKey) { press(.escape) }
                    key(KeyBar.tabKey) { press(.tab) }
                    Button {
                        sensory.fire(.selection)
                        ctrl.toggle()
                    } label: {
                        keyFace(KeyBar.controlKey.face)
                            .foregroundStyle(ctrl ? Palette.ink : Palette.accent)
                            .background(
                                ctrl ? Palette.accent : .clear,
                                in: RoundedRectangle(cornerRadius: Palette.Spacing.chipCornerRadius)
                            )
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
                .padding(.leading, Palette.Spacing.detailStack)
                .padding(.trailing, 16)
            }
            .scrollIndicatorsFlash(onAppear: true)
            .overlay(alignment: .trailing) {
                LinearGradient(
                    colors: [Palette.surface.opacity(0), Palette.surface],
                    startPoint: .leading, endPoint: .trailing
                )
                .frame(width: 16)
                .allowsHitTesting(false)
            }
            Divider()
                .frame(height: dividerHeight)
            Button {
                sensory.fire(.impact(weight: .light))
                typing.toggle()
            } label: {
                Label(
                    typing ? "Hide the keyboard" : "Show the keyboard",
                    systemImage: typing ? "keyboard.chevron.compact.down" : "keyboard"
                )
                .labelStyle(.iconOnly)
                .frame(minWidth: keyboardWidth, minHeight: keyHeight)
                .contentShape(Rectangle())
            }
        }
        .buttonStyle(.borderless)
        .font(.system(.body, design: .monospaced))
        .padding(.vertical, Palette.Spacing.detailStack)
        .background(Palette.surface)
        .sensoryCue(sensory)
    }

    private func key(_ spec: KeySpec, action: @escaping () -> Void) -> some View {
        Button {
            sensory.fire(.impact(weight: .light))
            action()
        } label: {
            keyFace(spec.face)
        }
        .accessibilityLabel(spec.accessibilityLabel)
    }

    private func arrow(_ label: LocalizedStringKey, _ systemImage: String, _ key: KeyName)
        -> some View
    {
        Button {
            sensory.fire(.impact(weight: .light))
            press(key)
        } label: {
            Label(label, systemImage: systemImage)
                .labelStyle(.iconOnly)
                .frame(minWidth: keyWidth, minHeight: keyHeight)
                .contentShape(Rectangle())
        }
    }

    private func keyFace(_ label: String) -> some View {
        Text(label)
            .padding(.horizontal, keyPadding)
            .frame(minWidth: keyWidth, minHeight: keyHeight)
            .contentShape(Rectangle())
    }
}
