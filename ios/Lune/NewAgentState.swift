import LunePhone
import SwiftUI

enum NewAgentDestination: Hashable {
    case agent(TerminalKey)
    case terminal(TerminalPlace)

    var buttonTitle: String {
        switch self {
        case .agent: "Open agent"
        case .terminal: "Open terminal"
        }
    }

    var systemImage: String {
        switch self {
        case .agent: "bubble.left"
        case .terminal: "terminal"
        }
    }
}

struct NewAgentDestinationView: View {
    let destination: NewAgentDestination

    var body: some View {
        switch destination {
        case .agent(let terminal):
            AgentSessionView(terminal: terminal)
        case .terminal(let place):
            TerminalPage(place: place)
        }
    }
}

struct NewAgentLaunchState: Equatable {
    let machine: String
    let isMachineOffline: Bool
    let hasBranch: Bool
    let hasPrompt: Bool
    let isLocked: Bool
    let isLanded: Bool

    init(
        machine: String,
        targetMachine: Machine?,
        branch: String,
        prompt: String,
        isLocked: Bool,
        isLanded: Bool
    ) {
        self.machine = machine
        self.isMachineOffline = !Self.isReached(targetMachine)
        self.hasBranch = !branch.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        self.hasPrompt = !prompt.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        self.isLocked = isLocked
        self.isLanded = isLanded
    }

    static func isReached(_ targetMachine: Machine?) -> Bool {
        targetMachine?.reached.isReached ?? false
    }

    var ready: Bool {
        !isLanded && !isMachineOffline && hasBranch
    }

    var canStart: Bool {
        ready && !isLocked && hasPrompt
    }

    var canDictate: Bool {
        !isLanded && !isLocked && !isMachineOffline
    }

    var bottomBarHint: String? {
        guard !isLanded, !isLocked else { return nil }
        if isMachineOffline {
            return "\(machine) is offline. Reconnect to start."
        }
        switch (hasBranch, hasPrompt) {
        case (false, false):
            return "Enter a branch name and prompt to start."
        case (false, true):
            return "Enter a branch name to start."
        case (true, false):
            return "Enter or dictate a prompt to start."
        case (true, true):
            return nil
        }
    }
}

enum NewAgentHandoffStatus: Equatable {
    case ready(NewAgentDestination)
    case waiting
    case offline(machine: String)

    init(destination: NewAgentDestination?, machine: String, isMachineOffline: Bool) {
        if let destination {
            self = .ready(destination)
        } else if isMachineOffline {
            self = .offline(machine: machine)
        } else {
            self = .waiting
        }
    }

    var destination: NewAgentDestination? {
        if case .ready(let destination) = self { destination } else { nil }
    }

    var showsPendingSection: Bool {
        if case .ready = self { false } else { true }
    }

    var showsProgress: Bool {
        if case .waiting = self { true } else { false }
    }

    var statusMessage: String? {
        switch self {
        case .ready:
            nil
        case .waiting:
            "Waiting for the terminal to appear…"
        case .offline(let machine):
            "\(machine) is offline. Refresh once it reconnects to open the terminal."
        }
    }
}

struct NewAgentHandoffSection: View {
    let handoff: NewAgentHandoffStatus
    let isRefreshing: Bool
    let onRefresh: () -> Void

    var body: some View {
        if let message = handoff.statusMessage {
            Section {
                if isRefreshing {
                    LabeledProgressView("Refreshing…")
                } else if handoff.showsProgress {
                    LabeledProgressView(LocalizedStringKey(message))
                } else {
                    Label(message, systemImage: "wifi.exclamationmark")
                        .font(.subheadline)
                        .foregroundStyle(Palette.mute)
                        .fixedSize(horizontal: false, vertical: true)
                }
                Button(action: onRefresh) {
                    Label(
                        isRefreshing ? "Refreshing…" : "Refresh",
                        systemImage: "arrow.clockwise"
                    )
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .touchTarget()
                }
                .disabled(isRefreshing)
            }
        }
    }
}
