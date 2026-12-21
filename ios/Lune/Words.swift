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

enum AgentAvailability: Equatable {
    case exited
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
        if machine.reached.isReached {
            assert(!machine.at.via.isEmpty, "reached route host must not be empty")
            self = .reached(request, route: machine.at)
        } else {
            self = .offline(request)
        }
    }

    var agentID: AgentID? {
        switch self {
        case .exited: nil
        case .offline(let request), .reached(let request, _): request.identity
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

    var showsWaitingContent: Bool {
        hasAgent
    }

    var staleFooter: String? {
        switch self {
        case .offline:
            "Agent status and screen may be out of date until this machine reconnects."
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

    var seatedTerminal: TerminalKey? { seated ? terminal : nil }

    var waits: Bool {
        if case .waiting = status { true } else { false }
    }
}

extension Reached {
    var isReached: Bool {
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
    var worktrees: [Worktree] {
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

extension WorktreeFlow {
    var active: Flow? {
        if case .active(let flow) = self { flow } else { nil }
    }

    var unread: String? {
        if case .unread(let why) = self { why } else { nil }
    }

    var canStartNew: Bool {
        switch self {
        case .none: true
        case .active(let flow): flow.canStartNew
        case .unread: false
        }
    }
}

extension FlowState {
    var isNoticeDismissed: Bool {
        switch self {
        case .paused(let noticeDismissed), .held(let noticeDismissed):
            noticeDismissed
        case .queued, .running, .landing, .waitingForGithub, .waitingForAgentQuota,
            .waitingInteractive, .confirmMerge, .merged, .readyToMerge, .reviewed:
            false
        }
    }
}

extension Flow {
    var harnessWords: (shown: String, spoken: String)? {
        switch (harness, harnessNext) {
        case (nil, nil): nil
        case (let now?, nil): (now.title, now.title)
        case (nil, let next?): ("→ \(next.title)", "switching to \(next.title)")
        case (let now?, let next?):
            ("\(now.title) → \(next.title)", "\(now.title), switching to \(next.title)")
        }
    }

    var canStartNew: Bool {
        switch state {
        case .merged, .readyToMerge, .reviewed: true
        case .queued, .running, .landing, .waitingForGithub, .waitingForAgentQuota,
            .waitingInteractive, .held, .confirmMerge, .paused:
            false
        }
    }

    var isHeld: Bool {
        if case .held = state { true } else { false }
    }

    var canEditLandHold: Bool {
        switch state {
        case .queued, .running, .waitingInteractive, .held, .paused, .waitingForGithub,
            .waitingForAgentQuota:
            true
        case .landing, .confirmMerge, .merged, .readyToMerge, .reviewed:
            false
        }
    }

    var hasLandHold: Bool {
        isHeld || pendingLandHold != nil
    }

    var pendingLandHoldLine: String? {
        guard !isHeld, let hold = pendingLandHold else { return nil }
        return "Hold before land: \(hold)"
    }

    var releaseHoldConfirmationDetail: String {
        if let detail, !detail.isEmpty {
            return detail
        }
        if let pendingLandHold, !pendingLandHold.isEmpty {
            return pendingLandHold
        }
        return "Manual hold before land."
    }

    var swipeControls: [FlowControl] {
        let priority: [FlowControl] = [.pause, .resume, .takeOver]
        let offered = controls.filter { !($0 == .advance && isHeld) }
        let others = offered.filter { !priority.contains($0) && !$0.isDestructive }
        let swipe = Array((priority.filter(offered.contains) + others).prefix(3))
        assert(Set(swipe).count == swipe.count)
        assert(swipe.allSatisfy { !$0.isDestructive && offered.contains($0) })
        assert(!isHeld || !swipe.contains(.advance))
        return swipe
    }

    var showsDetail: Bool {
        switch state {
        case .paused(let noticeDismissed), .held(let noticeDismissed): !noticeDismissed
        case .confirmMerge, .queued, .waitingForGithub, .waitingForAgentQuota: true
        case .running, .landing, .waitingInteractive, .merged, .readyToMerge, .reviewed: false
        }
    }

    var awaitingIdleText: String? {
        awaitingIdle.map { "Waiting: \($0)" }
    }

    var awaitingIdleMenuText: String? {
        awaitingIdle.map { "Recovery unavailable: \($0)" }
    }

    var displayDetail: String? {
        guard let resetsAt = limitResetsAt else { return detail }
        switch state {
        case .waitingForAgentQuota:
            let formatted = resetsAt.formatted(date: .abbreviated, time: .shortened)
            return "Waiting for agent quota · Resets \(formatted)"
        case .waitingForGithub:
            let formatted = resetsAt.formatted(date: .abbreviated, time: .shortened)
            return "Waiting for GitHub rate limit · Resets \(formatted)"
        case .queued, .running, .landing, .waitingInteractive, .held, .confirmMerge, .paused,
            .merged, .readyToMerge, .reviewed:
            return detail
        }
    }
}

extension FlowControl {
    var title: String {
        switch self {
        case .advance: "Advance"
        case .autoRest: "Auto the rest"
        case .pause: "Pause"
        case .resume: "Resume"
        case .retryStep: "Retry step"
        case .skipStep: "Skip step"
        case .takeOver: "Take over"
        case .dismissNotice: "Dismiss notice"
        case .abort: "Abort flow"
        }
    }

    func title(for state: FlowState) -> String {
        if self == .pause, state == .waitingForAgentQuota {
            return "Cancel auto-resume"
        }
        if self == .advance, case .held = state {
            return "Release hold & land"
        }
        return title
    }

    func systemImage(for state: FlowState) -> String {
        if self == .advance, case .held = state {
            return "hand.raised.slash"
        }
        return systemImage
    }

    var systemImage: String {
        switch self {
        case .advance: "forward.frame"
        case .autoRest: "bolt"
        case .pause: "pause"
        case .resume: "play"
        case .retryStep: "arrow.clockwise"
        case .skipStep: "forward.end"
        case .takeOver: "person.fill"
        case .dismissNotice: "bell.slash"
        case .abort: "xmark.octagon"
        }
    }

    var isDestructive: Bool {
        self == .abort
    }

    var supportsHarnessSwitch: Bool {
        self == .resume || self == .retryStep
    }
}
