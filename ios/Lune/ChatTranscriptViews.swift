import LunePhone
import SwiftUI

enum ChatHostMenuStatus: Equatable {
    case online
    case away(AwayReach)
    case removed

    init(machine: String, in machines: [MachineReach]) {
        precondition(!machine.isEmpty, "machine must not be empty")
        guard let matched = machines.first(where: { $0.name == machine }) else {
            self = .removed
            return
        }
        if let away = matched.away?.status {
            self = .away(away)
        } else {
            self = .online
        }
    }

    var allowsHarnessSwitch: Bool { self != .removed }

    var indicatorSymbol: String? {
        switch self {
        case .online: nil
        case .away(let away): away.indicatorSymbol
        case .removed: "desktopcomputer.trianglebadge.exclamationmark"
        }
    }

    var indicatorColor: Color {
        switch self {
        case .online: Palette.mute
        case .away(let away): away.indicatorColor
        case .removed: Palette.red
        }
    }

    func accessibilityValue(harness: String, host: String) -> String {
        precondition(!harness.isEmpty, "harness must not be empty")
        precondition(!host.isEmpty, "host must not be empty")
        switch self {
        case .online:
            return MachineReachability.selectorAccessibilityValue(
                prefix: harness, host: host, away: nil)
        case .away(let away):
            return MachineReachability.selectorAccessibilityValue(
                prefix: harness, host: host, away: away)
        case .removed:
            return "\(harness), \(host), unavailable"
        }
    }
}

struct ChatHostMenu: View {
    let current: ChatThread
    let machines: [MachineReach]
    let pick: (String, Harness) -> Void

    var body: some View {
        let status = ChatHostMenuStatus(machine: current.machine, in: machines)
        Menu {
            HarnessPicker(
                selection: Binding(
                    get: { current.harness },
                    set: { pick(current.machine, $0) }
                )
            )
            .disabled(!status.allowsHarnessSwitch)
            MachineReachabilityPicker(
                machines: machines,
                selection: Binding(
                    get: { current.machine },
                    set: { pick($0, current.harness) }
                )
            )
        } label: {
            VStack(spacing: 1) {
                HStack(spacing: 5) {
                    Text(current.harness.title).font(.headline)
                    Image(systemName: "chevron.down").font(.caption2).accessibilityHidden(true)
                }
                HStack(spacing: 4) {
                    if let symbol = status.indicatorSymbol {
                        Image(systemName: symbol)
                            .font(.caption2)
                            .foregroundStyle(status.indicatorColor)
                            .accessibilityHidden(true)
                    }
                    Text(current.machine)
                        .font(.caption)
                        .foregroundStyle(status.indicatorColor)
                }
            }
            .lineLimit(1)
            .truncationMode(.middle)
            .foregroundStyle(Palette.text)
            .touchTarget()
        }
        .accessibilityLabel("Choose agent and machine")
        .accessibilityValue(
            status.accessibilityValue(harness: current.harness.title, host: current.machine)
        )
    }
}

enum ChatHostBanner: Equatable {
    case away(AwayMachine)
    case removed(machine: String, reason: String)

    init?(machine: String, in machines: [MachineReach]) {
        precondition(!machine.isEmpty, "machine must not be empty")
        if let matched = machines.first(where: { $0.name == machine }) {
            guard let away = matched.away else { return nil }
            self = .away(away)
            return
        }
        guard !machines.isEmpty,
            let reason = MachineReachability.blockedReason(machine: machine, reached: nil)
        else { return nil }
        self = .removed(machine: machine, reason: reason)
    }
}

struct RemovedHostBanner: View {
    let machine: String
    let reason: String
    let switchAction: HostSwitchAction?

    init(machine: String, reason: String, switchAction: HostSwitchAction?) {
        precondition(!machine.isEmpty, "removed host name must not be empty")
        precondition(!reason.isEmpty, "removed host reason must not be empty")
        self.machine = machine
        self.reason = reason
        self.switchAction = switchAction
    }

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

struct ChatExchange: View, Equatable {
    let turn: AskTurn
    let harness: Harness
    let canRetry: Bool
    let canEdit: Bool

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
            if !turn.renderedSteps.isEmpty {
                Label(harness.title, image: "harness-\(harness.program)")
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(Palette.mute)
                ForEach(turn.renderedSteps) { step in
                    StepRow(step: step).equatable().lineSpacing(4)
                }
            }
            if let stopped = turn.stopped {
                TurnStopActionsNotice(
                    stopped: stopped,
                    turn: turn,
                    canRetry: canRetry,
                    canEdit: canEdit
                )
            }
        }
    }
}
