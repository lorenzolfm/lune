import LunePhone
import Observation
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

    var readyAnnouncement: String {
        switch self {
        case .agent: "Agent ready"
        case .terminal: "Terminal ready"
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

    static func routeHost(for machine: String, reach: MachineReach?) -> String {
        precondition(!machine.isEmpty, "machine name must not be empty")
        if let reach {
            precondition(reach.name == machine, "machine reach must match target machine")
            return reach.via
        }
        return machine
    }
}

@Observable
final class NewAgentRefresh {
    private(set) var isRefreshing = false
    @ObservationIgnored private var activeTask: Task<Void, Never>?
    @ObservationIgnored private var activeToken: UInt64 = 0

    @discardableResult
    func start(_ action: @escaping @MainActor () async -> Void) -> Bool {
        guard activeTask == nil else { return false }
        _ = begin(action)
        return true
    }

    func refresh(_ action: @escaping @MainActor () async -> Void) async {
        guard !Task.isCancelled else { return }
        if let active = activeTask {
            await active.value
            return
        }
        let task = begin(action)
        await withTaskCancellationHandler {
            await task.value
        } onCancel: {
            task.cancel()
        }
    }

    func cancel() {
        activeToken &+= 1
        activeTask?.cancel()
        activeTask = nil
        isRefreshing = false
    }

    private func begin(_ action: @escaping @MainActor () async -> Void) -> Task<Void, Never> {
        precondition(activeTask == nil, "refresh must not start while another refresh is active")
        activeToken &+= 1
        let token = activeToken
        isRefreshing = true
        let task = Task { [weak self] in
            defer {
                if let self, self.activeToken == token {
                    self.activeTask = nil
                    self.isRefreshing = false
                }
            }
            await action()
        }
        activeTask = task
        return task
    }
}

struct NewAgentLaunchChoices {
    var harness = Harness.claudeCode {
        didSet {
            guard harness != oldValue else { return }
            effortLevels = LunePhone.effortLevels(harness: harness)
            permissionNotice = notice()
            model = ""
            if !effortLevels.contains(effort) {
                effort = ""
            }
        }
    }
    var permissionMode: PermissionMode? {
        didSet {
            guard permissionMode != oldValue else { return }
            permissionNotice = notice()
        }
    }
    var model = ""
    var effort = ""
    private(set) var effortLevels: [String]
    private(set) var permissionNotice: String?

    init() {
        effortLevels = LunePhone.effortLevels(harness: harness)
    }

    var launchOptions: LaunchOptions? {
        let trimmedModel = model.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmedModel.isEmpty && effort.isEmpty && permissionMode == nil {
            return nil
        }
        return LaunchOptions(
            model: trimmedModel.isEmpty ? nil : trimmedModel,
            effort: effort.isEmpty ? nil : effort,
            permissionMode: permissionMode
        )
    }

    private func notice() -> String? {
        permissionMode.flatMap { LunePhone.permissionNotice(harness: harness, mode: $0) }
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

    var composerAccess: ComposerAccess {
        guard !isLanded, !isLocked else { return .locked }
        switch reach {
        case .reached: return .full
        case .reaching, .offline: return .draftOnly
        }
    }

    var ready: Bool {
        composerAccess.canSend && hasBranch
    }

    var canStart: Bool {
        ready && hasPrompt
    }

    var canDictate: Bool {
        composerAccess.canDictate
    }

    var bottomBarHint: String? {
        guard composerAccess != .locked else { return nil }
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

enum NewAgentDismissGuard: Equatable {
    case clean
    case draft
    case launching
    case landed

    init(_ launch: NewAgentLaunchState, choices: NewAgentLaunchChoices, isDictating: Bool) {
        if launch.isLanded {
            self = .landed
        } else if launch.isLocked {
            self = .launching
        } else if launch.hasBranch || launch.hasPrompt || choices.launchOptions != nil
            || isDictating
        {
            self = .draft
        } else {
            self = .clean
        }
    }

    var blocksInteractiveDismiss: Bool {
        switch self {
        case .clean, .landed: false
        case .draft, .launching: true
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

    func settledSpoken(isRefreshing: Bool) -> SettledSpoken? {
        switch self {
        case .ready(let destination):
            SettledSpoken(Spoken(destination.readyAnnouncement))
        case .waiting:
            SettledSpoken(
                Spoken(
                    isRefreshing ? "Refreshing…" : "Waiting for the terminal to appear…", .low),
                settles: AnnouncementBus.busySettle)
        case .reaching, .offline:
            isRefreshing
                ? SettledSpoken(Spoken("Refreshing…", .low), settles: AnnouncementBus.busySettle)
                : nil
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
