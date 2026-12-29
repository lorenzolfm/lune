import LunePhone
import SwiftUI

struct RemovedHostBanner: View {
    let machine: String
    let reason: String
    let switchAction: HostSwitchAction?

    var body: some View {
        VStack(alignment: .leading, spacing: Palette.Spacing.inline) {
            Label(machine, systemImage: "desktopcomputer.trianglebadge.exclamationmark")
                .font(Palette.Typography.rowTitle)
                .foregroundStyle(Palette.text)
            Text(reason)
                .font(Palette.Typography.rowSubtitle)
                .foregroundStyle(Palette.mute)
            if let switchAction {
                let buttonTitle = "Switch to \(switchAction.target)"
                Button(action: switchAction.perform) {
                    Label(buttonTitle, systemImage: "arrow.left.arrow.right")
                        .font(Palette.Typography.rowSubtitle.weight(.medium))
                        .foregroundStyle(Palette.accent)
                        .touchTarget()
                }
                .buttonStyle(.borderless)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 16)
        .padding(.vertical, 12)
        .background(Palette.surface, in: RoundedRectangle(cornerRadius: 14))
    }
}

struct ChatExchange: View {
    let turn: AskTurn
    let harness: Harness
    let retry: (() -> Void)?
    let edit: (() -> Void)?

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text(verbatim: turn.words)
                .textSelection(.enabled)
                .padding(.horizontal, 16)
                .padding(.vertical, 11)
                .background(Palette.lifted, in: RoundedRectangle(cornerRadius: 20))
                .padding(.leading, 38)
                .frame(maxWidth: .infinity, alignment: .trailing)
                .accessibilityLabel("You, \(turn.words)")
            if !turn.steps.isEmpty {
                Label(harness.title, image: "harness-\(harness.program)")
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(Palette.mute)
                ForEach(Array(turn.steps.enumerated()), id: \.offset) { _, step in
                    StepRow(step: step).lineSpacing(4)
                }
            }
            if let stopped = turn.stopped {
                TurnStopNotice(stopped: stopped, retry: retry, edit: edit)
            }
        }
    }
}
