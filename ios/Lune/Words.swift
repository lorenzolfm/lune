import Foundation
import LunePhone

struct AgentID: Hashable {
    let machine: String
    let pid: UInt32
    let startedAt: Date?
}

struct AgentScreenRequest: Equatable {
    let identity: AgentID
    let status: Status
    let since: Date?

    init(_ agent: Agent) {
        identity = agent.identity
        status = agent.status
        since = agent.since
    }
}

enum AgentScreenReading: Equatable {
    case idle
    case load(AgentScreenRequest, route: At)

    var shouldLoad: Bool {
        if case .load = self { true } else { false }
    }
}

enum AgentScreenPlaceholder: Equatable {
    case loading
    case reaching(machine: String)
    case offline
}

enum AgentScreen<Content> {
    case empty
    case loaded(Content)
    case failed(String, cached: Content?)

    var content: Content? {
        switch self {
        case .empty: nil
        case .loaded(let content): content
        case .failed(_, let cached): cached
        }
    }

    var hasContent: Bool {
        content != nil
    }

    var error: String? {
        if case .failed(let why, _) = self { why } else { nil }
    }

    var disconnected: Self {
        content.map(Self.loaded) ?? .empty
    }

    mutating func beginLoad() {
        self = disconnected
    }

    mutating func finishLoad(_ content: Content) {
        self = .loaded(content)
    }

    @discardableResult
    mutating func failLoad(_ why: String, availability: AgentAvailability) -> Bool {
        guard availability.isReached else {
            self = disconnected
            return false
        }
        self = .failed(why, cached: content)
        return true
    }

    func visibleError(for availability: AgentAvailability) -> String? {
        guard availability.isReached else { return nil }
        return error
    }

    func placeholder(for availability: AgentAvailability) -> AgentScreenPlaceholder? {
        guard content == nil else { return nil }
        switch availability {
        case .exited:
            return nil
        case .reached:
            return error == nil ? .loading : nil
        case .reaching(let request):
            return .reaching(machine: request.identity.machine)
        case .offline:
            return .offline
        }
    }
}

extension AgentScreen: Equatable where Content: Equatable {}

enum AgentAvailability: Equatable {
    case exited
    case reaching(AgentScreenRequest)
    case offline(AgentScreenRequest)
    case reached(AgentScreenRequest, route: At)

    init(agent: Agent?, machine: Machine?) {
        guard let agent else {
            self = .exited
            return
        }
        let request = AgentScreenRequest(agent)
        guard let machine else {
            self = .offline(request)
            return
        }
        precondition(
            agent.machine == machine.name,
            "agent and machine must belong to the same host")
        switch machine.reached {
        case .reached:
            assert(!machine.at.via.isEmpty, "reached route host must not be empty")
            self = .reached(request, route: machine.at)
        case .reaching:
            self = .reaching(request)
        case .unreached:
            self = .offline(request)
        }
    }

    var agentID: AgentID? {
        switch self {
        case .exited: nil
        case .reaching(let request), .offline(let request), .reached(let request, _):
            request.identity
        }
    }

    var hasAgent: Bool {
        agentID != nil
    }

    var isReached: Bool {
        if case .reached = self { true } else { false }
    }

    var canInteract: Bool {
        isReached
    }

    func composerAccess(busy: Bool) -> ComposerAccess {
        guard !busy else { return .locked }
        switch self {
        case .exited: return .locked
        case .reaching, .offline: return .draftOnly
        case .reached: return .full
        }
    }

    var showsWaitingContent: Bool {
        hasAgent
    }

    func staleFooter(hasScreen: Bool) -> String? {
        switch self {
        case .reaching, .offline:
            hasScreen
                ? "Agent status and screen may be out of date until this machine reconnects."
                : "Agent status may be out of date until this machine reconnects."
        case .exited, .reached:
            nil
        }
    }

    func screenReading(active: Bool) -> AgentScreenReading {
        guard active, case .reached(let request, let route) = self else {
            return .idle
        }
        return .load(request, route: route)
    }

    func clearsScreenState(after previous: AgentAvailability) -> Bool {
        switch (previous.agentID, agentID) {
        case (nil, _):
            false
        case (.some, nil):
            true
        case (let before?, let now?):
            before != now
        }
    }
}

extension Agent {
    var identity: AgentID { AgentID(machine: machine, pid: pid, startedAt: startedAt) }

    nonisolated var seatedTerminal: TerminalKey? { seated ? terminal : nil }

    var headline: String { flowTitle ?? name }

    nonisolated var waits: Bool {
        if case .waiting = status { true } else { false }
    }
}

extension Reached {
    nonisolated var isReached: Bool {
        if case .reached = self { true } else { false }
    }
}

extension Status {
    var words: String {
        switch self {
        case .busy: "busy"
        case .idle: "idle"
        case .stopped: "stopped"
        case .done(let message): message ?? "finished"
        case .waiting(let why, let message): message ?? why.words
        case .error(let message): message ?? "failed"
        case .shell: "at its shell"
        case .other(let said): said
        case .untold: "says nothing of itself"
        }
    }
}

extension Why {
    var words: String {
        switch self {
        case .permission: "asks for permission"
        case .input: "waits for your words"
        case .auth: "needs sign-in"
        case .dialog: "shows a dialog"
        case .other(let said): said
        case .untold: "waits"
        }
    }
}

extension Holds {
    nonisolated var worktrees: [Worktree] {
        switch self {
        case .folder(let worktree): [worktree]
        case .clone(let worktrees, _): worktrees
        case .untold: []
        }
    }

    var unlisted: String? {
        switch self {
        case .clone(_, .unlisted(let why)): why
        case .untold: copyText(key: .worktreesUnavailable).message
        case .folder, .clone(_, .listed), .clone(_, .untold): nil
        }
    }
}

extension Checkout {
    var words: String {
        rebasing ? "\(branch) · rebasing" : branch
    }
}

extension Seen {
    var words: String? {
        switch self {
        case .missing: "missing"
        case .unread: "unread"
        case .noBranch: "no branch"
        case .working: nil
        case .pullRequestOpen(let conflicting):
            conflicting ? "pull request open · merge conflicts" : "pull request open"
        case .checksFailing(let conflicting):
            conflicting ? "checks failing · merge conflicts" : "checks failing"
        case .merged: "merged"
        case .untold: nil
        }
    }
}

extension Mergeability {
    var words: String? {
        switch self {
        case .conflicting: "conflicts"
        case .mergeable, .unknown, .untold: nil
        }
    }
}

extension LuneView {
    var title: String {
        if let orchestrator {
            switch orchestrator.role {
            case .main: return "Main orchestrator"
            case .project: return "Orchestrator"
            }
        }
        return name ?? topic ?? command ?? "shell"
    }

    var key: TerminalKey? {
        if case .key(let key) = found { key } else { nil }
    }
}

extension Harness {
    var program: String {
        switch self {
        case .claudeCode: "claude"
        case .pi: "pi"
        case .antigravity: "agy"
        case .codex: "codex"
        }
    }
}

extension Found {
    var words: String? {
        switch self {
        case .key, .untold: nil
        case .lost: copyText(key: .terminalEnded).summary
        case .looking: copyText(key: .terminalReconnecting).summary
        case .sleeping(let harness): "sleeping (\(harness.program))"
        case .unread(let why): why
        }
    }
}

extension Landed {
    var worktreeID: UInt64 {
        switch self {
        case .started(let worktree), .found(let worktree), .shell(let worktree):
            worktree
        }
    }

    var startedAgent: Bool {
        switch self {
        case .started: true
        case .found, .shell: false
        }
    }

    var words: String {
        switch self {
        case .started: "The agent starts in a new worktree."
        case .found:
            "The branch already has a worktree, so no agent started. Use another branch name, or open that worktree from the project."
        case .shell: copyText(key: .worktreeShellOpened).summary
        }
    }
}
