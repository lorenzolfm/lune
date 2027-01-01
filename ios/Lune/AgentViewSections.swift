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
        case .reaching, .offline:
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
                    AdaptiveRowHeader(trailingWidth: .flexible) {
                        HStack(spacing: Palette.Spacing.inline) {
                            StatusDot(
                                tint: agent.mark.tint,
                                status: agent.mark.words == agent.status.words
                                    ? nil : agent.mark.words
                            )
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

enum ScreenDisclosure {
    case automatic
    case expanded
    case collapsed

    func isExpanded(hasMessage: Bool) -> Bool {
        switch self {
        case .automatic: !hasMessage
        case .expanded: true
        case .collapsed: false
        }
    }
}

struct AgentScreenWrapToggle: View {
    enum Presentation: Equatable {
        case unwrapped
        case wrapped

        init(isWrapped: Bool) {
            self = isWrapped ? .wrapped : .unwrapped
        }

        var symbolName: String? {
            switch self {
            case .unwrapped: nil
            case .wrapped: "checkmark"
            }
        }

        var fontWeight: Font.Weight {
            switch self {
            case .unwrapped: .regular
            case .wrapped: .semibold
            }
        }

        var foregroundStyle: Color {
            switch self {
            case .unwrapped: Palette.accent
            case .wrapped: Palette.ink
            }
        }

        var backgroundStyle: Color {
            switch self {
            case .unwrapped: .clear
            case .wrapped: Palette.accent
            }
        }

        var hasSelectedBorder: Bool {
            switch self {
            case .unwrapped: false
            case .wrapped: true
            }
        }
    }

    @Binding var isWrapped: Bool

    var body: some View {
        let presentation = Presentation(isWrapped: isWrapped)
        Toggle(isOn: $isWrapped) {
            HStack(spacing: Palette.Spacing.inline) {
                if let symbolName = presentation.symbolName {
                    Image(systemName: symbolName)
                        .accessibilityHidden(true)
                }
                Text("Wrap")
                    .fixedSize(horizontal: false, vertical: true)
            }
            .fontWeight(presentation.fontWeight)
            .foregroundStyle(presentation.foregroundStyle)
            .padding(.horizontal, 12)
            .padding(.vertical, 6)
            .background(
                presentation.backgroundStyle,
                in: RoundedRectangle(cornerRadius: Palette.Spacing.chipCornerRadius)
            )
            .controlBorder(
                cornerRadius: Palette.Spacing.chipCornerRadius,
                selected: presentation.hasSelectedBorder
            )
            .touchTarget()
        }
        .toggleStyle(.button)
        .buttonStyle(.borderless)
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
                    AgentScreenWrapToggle(isWrapped: $wrapScreen)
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

struct AgentScreenPlaceholderView: View {
    let placeholder: AgentScreenPlaceholder

    var body: some View {
        switch placeholder {
        case .loading:
            LabeledProgressView("Loading agent screen")
        case .reaching(let machine):
            LabeledProgressView("Reaching \(machine)…")
        case .offline:
            Section {
                ContentUnavailableView(
                    "Screen unavailable offline",
                    systemImage: "wifi.exclamationmark",
                    description: Text("The agent screen will load when this machine reconnects."))
            }
        }
    }
}
