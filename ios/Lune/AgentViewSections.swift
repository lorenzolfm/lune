import LunePhone
import SwiftUI

enum AgentScreenStatus: Equatable {
    case unavailable(machine: String)
    case loading

    init?(
        availability: AgentAvailability, machine: String, hasWaiting: Bool, hasUnreadError: Bool,
        isActive: Bool
    ) {
        guard isActive else { return nil }
        switch availability {
        case .exited:
            precondition(!machine.isEmpty, "agent machine name must not be empty")
            self = .unavailable(machine: machine)
        case .reached:
            guard !hasWaiting, !hasUnreadError else { return nil }
            self = .loading
        case .offline:
            return nil
        }
    }

    var settledSpoken: SettledSpoken {
        switch self {
        case .unavailable(let machine):
            precondition(!machine.isEmpty, "agent machine name must not be empty")
            return SettledSpoken(
                Spoken("\(copyText(key: .agentUnavailable).summary) on \(machine)"))
        case .loading:
            return SettledSpoken(
                Spoken("Loading agent screen", .low), settles: AnnouncementBus.busySettle)
        }
    }
}

struct AgentStatusHeader: View {
    let agent: Agent?
    let machine: String

    init(agent: Agent?, machine: String) {
        precondition(!machine.isEmpty, "agent machine name must not be empty")
        if let agent {
            precondition(
                agent.machine == machine,
                "agent and header machine must belong to the same host")
        }
        self.agent = agent
        self.machine = machine
    }

    var body: some View {
        if let agent {
            Section {
                VStack(alignment: .leading, spacing: Palette.Spacing.inline) {
                    AdaptiveRowHeader {
                        HStack(spacing: Palette.Spacing.inline) {
                            StatusDot(tint: agent.mark.tint, status: agent.mark.words)
                                .accessibilityHidden(agent.mark.words == agent.status.words)
                            Text(agent.status.words)
                                .font(Palette.Typography.rowSubtitle)
                                .foregroundStyle(Palette.status(waits: agent.waits))
                        }
                    } trailing: {
                        Label(agent.machine, systemImage: "desktopcomputer")
                            .font(Palette.Typography.rowSubtitle)
                            .foregroundStyle(Palette.mute)
                    }
                    if let placed = agent.placed {
                        ProjectLabel(project: placed.project, worktree: placed.worktreeName)
                            .font(Palette.Typography.rowSubtitle)
                            .foregroundStyle(Palette.mute)
                    }
                }
            }
        } else {
            Section {
                let unavailable = copyText(key: .agentUnavailable)
                ContentUnavailableView(
                    unavailable.summary,
                    systemImage: "person.crop.circle.badge.questionmark",
                    description: Text(
                        "Lune can’t find this agent on \(machine). \(unavailable.hint)"))
            }
        }
    }
}

struct AgentScreenCard: View {
    let screen: String
    @Binding var isExpanded: Bool
    @Binding var wrapScreen: Bool

    var body: some View {
        DisclosureGroup(isExpanded: $isExpanded) {
            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Spacer()
                    Toggle("Wrap", isOn: $wrapScreen)
                        .toggleStyle(.button)
                        .controlSize(.small)
                }
                if wrapScreen {
                    Text(screen)
                        .font(Palette.Typography.monoLog)
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                } else {
                    ScrollView(.horizontal) {
                        Text(screen)
                            .font(Palette.Typography.monoLog)
                            .textSelection(.enabled)
                            .fixedSize()
                    }
                    .defaultScrollAnchor(.bottomLeading)
                }
            }
        } label: {
            Text("Screen")
        }
    }
}

struct AgentMenuChoices: View {
    let choices: [String]
    let chosen: UInt32
    let onChoose: (UInt32, String) -> Void

    var body: some View {
        ForEach(Array(choices.enumerated()), id: \.offset) { index, label in
            let isChosen = index == chosen
            Button {
                guard let choiceIndex = UInt32(exactly: index) else {
                    preconditionFailure("menu choice index exceeds UInt32")
                }
                onChoose(choiceIndex, label)
            } label: {
                HStack(spacing: 12) {
                    Text("\(index + 1). \(label)")
                        .multilineTextAlignment(.leading)
                        .fontWeight(isChosen ? .semibold : .regular)
                        .foregroundStyle(isChosen ? Palette.accent : Palette.text)
                    Spacer()
                    Image(systemName: isChosen ? "checkmark.circle.fill" : "circle")
                        .foregroundStyle(isChosen ? Palette.accent : Palette.mute)
                        .accessibilityHidden(true)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .touchTarget()
            }
            .accessibilitySelected(isChosen)
        }
    }
}
