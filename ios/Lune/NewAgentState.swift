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

enum NewAgentReach: Equatable {
    case reached
    case reaching
    case offline

    init(_ reach: MachineReach?) {
        switch reach?.reached {
        case .reached: self = .reached
        case .reaching: self = .reaching
        case .unreached, nil: self = .offline
        }
    }

    init(_ machine: Machine?) {
        self.init(machine.map(MachineReach.init))
    }
}

struct NewAgentLaunchOptionCache {
    private(set) var harness: Harness
    private(set) var permissionMode: PermissionMode?
    private(set) var effortLevels: [String]
    private(set) var permissionNotice: String?
    private let loadEffortLevels: (Harness) -> [String]
    private let loadPermissionNotice: (Harness, PermissionMode) -> String?

    init(
        harness: Harness = .claudeCode,
        permissionMode: PermissionMode? = nil,
        loadEffortLevels: @escaping (Harness) -> [String] = { LunePhone.effortLevels(harness: $0) },
        loadPermissionNotice: @escaping (Harness, PermissionMode) -> String? = {
            LunePhone.permissionNotice(harness: $0, mode: $1)
        }
    ) {
        self.harness = harness
        self.permissionMode = permissionMode
        self.loadEffortLevels = loadEffortLevels
        self.loadPermissionNotice = loadPermissionNotice
        self.effortLevels = loadEffortLevels(harness)
        self.permissionNotice = permissionMode.flatMap { loadPermissionNotice(harness, $0) }
    }

    mutating func update(
        harness nextHarness: Harness,
        permissionMode nextPermissionMode: PermissionMode?
    ) {
        let harnessChanged = nextHarness != harness
        let modeChanged = nextPermissionMode != permissionMode
        guard harnessChanged || modeChanged else { return }

        if harnessChanged {
            harness = nextHarness
            effortLevels = loadEffortLevels(nextHarness)
        }
        if modeChanged {
            permissionMode = nextPermissionMode
        }
        permissionNotice = nextPermissionMode.flatMap {
            loadPermissionNotice(nextHarness, $0)
        }
    }
}

struct NewAgentLaunchState: Equatable {
    let machine: String
    let reach: NewAgentReach
    let hasBranch: Bool
    let hasPrompt: Bool
    let isLocked: Bool
    let isLanded: Bool

    init(
        machine: String,
        reach: NewAgentReach,
        branch: String,
        prompt: String,
        isLocked: Bool,
        isLanded: Bool
    ) {
        precondition(!machine.isEmpty, "machine name must not be empty")
        self.machine = machine
        self.reach = reach
        self.hasBranch = !branch.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        self.hasPrompt = !prompt.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        self.isLocked = isLocked
        self.isLanded = isLanded
    }

    var ready: Bool {
        !isLanded && reach == .reached && hasBranch
    }

    var canStart: Bool {
        ready && !isLocked && hasPrompt
    }

    var canDictate: Bool {
        !isLanded && !isLocked && reach == .reached
    }

    var bottomBarHint: String? {
        guard !isLanded, !isLocked else { return nil }
        switch reach {
        case .reached: return missingFieldHint
        case .reaching: return "Reaching \(machine)…"
        case .offline: return "\(machine) is offline. Reconnect to start."
        }
    }

    private var missingFieldHint: String? {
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
    case reaching(machine: String)
    case offline(machine: String)

    init(destination: NewAgentDestination?, machine: String, reach: NewAgentReach) {
        precondition(!machine.isEmpty, "machine name must not be empty")
        if let destination {
            self = .ready(destination)
        } else {
            switch reach {
            case .reached: self = .waiting
            case .reaching: self = .reaching(machine: machine)
            case .offline: self = .offline(machine: machine)
            }
        }
    }

    var destination: NewAgentDestination? {
        if case .ready(let destination) = self { destination } else { nil }
    }

    var showsProgress: Bool {
        switch self {
        case .waiting, .reaching: true
        case .ready, .offline: false
        }
    }

    var statusMessage: String? {
        switch self {
        case .ready:
            nil
        case .waiting:
            "Waiting for the terminal to appear…"
        case .reaching(let machine):
            "Reaching \(machine)…"
        case .offline(let machine):
            "\(machine) is offline. Refresh to try reaching it again."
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
                    Label("Refresh", systemImage: "arrow.clockwise")
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .touchTarget()
                }
                .disabled(isRefreshing)
            }
        }
    }
}
