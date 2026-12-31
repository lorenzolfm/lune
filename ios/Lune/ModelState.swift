import Foundation
import LunePhone
import Synchronization

struct ProjectSeat: Hashable {
    let machine: String
    let project: UInt64
}

nonisolated struct WorktreeKey: Hashable, Sendable {
    let machine: String
    let id: UInt64
}

struct WatchedReach: Identifiable, Equatable {
    let host: String
    let reached: Reached

    var id: String { host }

    init(host: String, reached: Reached) {
        precondition(!host.isEmpty, "watched host must not be empty")
        self.host = host
        self.reached = reached
    }

    init(_ reach: Reach) {
        self.init(host: reach.host, reached: reach.reached)
    }
}

enum WatchState {
    case idle
    case watching
    case paused
}

enum Heard {
    case reaching(Telling?)
    case told(Telling)
    case lost(Telling?, why: Explained, since: Date?)

    var unwatched: Heard {
        switch self {
        case .reaching: self
        case .told(let telling): .reaching(telling)
        case .lost: self
        }
    }
}

enum Wire {
    case refused(why: Explained, last: Telling?, since: Date?)
    case watching(core: Core, heard: Heard)
}

struct Reach: Identifiable {
    let id: UInt64
    let host: String
    var wire: Wire

    var isRefused: Bool {
        if case .refused = wire { true } else { false }
    }

    var reached: Reached {
        switch wire {
        case .refused(let why, _, let since): .unreached(why: why, since: since)
        case .watching(_, .lost(_, let why, let since)): .unreached(why: why, since: since)
        case .watching(_, .reaching): .reaching
        case .watching(_, .told): .reached
        }
    }

    var telling: Telling? {
        switch wire {
        case .refused(_, let last, _), .watching(_, .reaching(let last)): last
        case .watching(_, .told(let telling)): telling
        case .watching(_, .lost(let telling, _, _)): telling
        }
    }

    func watched(known: UInt64?) -> Watched {
        Watched(luned: host, reached: reached, known: known, telling: telling)
    }
}

nonisolated struct GatherInput: Sendable {
    let watched: [Watched]
    let visits: Visits
}

nonisolated final class ReachWatcher: Observer {
    private let onChanged: @MainActor @Sendable (Telling) -> Void
    private let onLost: @MainActor @Sendable (Explained) -> Void

    init(
        onChanged: @escaping @MainActor @Sendable (Telling) -> Void,
        onLost: @escaping @MainActor @Sendable (Explained) -> Void
    ) {
        self.onChanged = onChanged
        self.onLost = onLost
    }

    func changed(telling: Telling) {
        let onChanged = self.onChanged
        Task { @MainActor in onChanged(telling) }
    }

    func lost(why: Explained) {
        let onLost = self.onLost
        Task { @MainActor in onLost(why) }
    }
}

nonisolated struct TerminalID: Hashable, Sendable {
    let machine: String
    let visitKey: String

    init(_ terminal: TerminalKey) {
        self.machine = terminal.machine()
        self.visitKey = terminal.visitKey()
    }
}

nonisolated private final class TerminalIDBox: Sendable {
    let value: TerminalID

    init(_ value: TerminalID) {
        self.value = value
    }
}

nonisolated private final class TerminalIDCache: Sendable {
    static let shared = TerminalIDCache()

    private let boxes = Mutex(
        NSMapTable<TerminalKey, TerminalIDBox>(
            keyOptions: [.weakMemory, .objectPointerPersonality],
            valueOptions: [.strongMemory]))

    func id(for terminal: TerminalKey) -> TerminalID {
        boxes.withLock { boxes in
            if let box = boxes.object(forKey: terminal) {
                return box.value
            }
            let box = TerminalIDBox(TerminalID(terminal))
            boxes.setObject(box, forKey: terminal)
            return box.value
        }
    }
}

extension TerminalKey {
    nonisolated var terminalID: TerminalID { TerminalIDCache.shared.id(for: self) }
}

nonisolated private func sameTerminal(_ lhs: TerminalKey?, _ rhs: TerminalKey?) -> Bool {
    if lhs === rhs {
        return true
    }
    guard let lhs, let rhs else {
        return false
    }
    return lhs.terminalID == rhs.terminalID
}

nonisolated func sameModel(_ lhs: Model?, _ rhs: Model?) -> Bool {
    !ModelDiff.between(lhs, rhs).hasChanges
}

nonisolated func sameNeeds(_ lhs: [Need], _ rhs: [Need]) -> Bool {
    guard lhs.count == rhs.count else { return false }
    return zip(lhs, rhs).allSatisfy(sameNeed)
}

nonisolated private func sameNeed(_ lhs: Need, _ rhs: Need) -> Bool {
    lhs.id == rhs.id
        && lhs.machine == rhs.machine
        && lhs.project == rhs.project
        && lhs.what == rhs.what
        && lhs.action == rhs.action
        && lhs.since == rhs.since
        && sameTerminal(lhs.terminal, rhs.terminal)
}

nonisolated func sameFlows(_ lhs: [FlowEntry], _ rhs: [FlowEntry]) -> Bool {
    guard lhs.count == rhs.count else { return false }
    return zip(lhs, rhs).allSatisfy(sameFlow)
}

nonisolated private func sameFlow(_ lhs: FlowEntry, _ rhs: FlowEntry) -> Bool {
    lhs.machine == rhs.machine
        && lhs.project == rhs.project
        && lhs.worktree == rhs.worktree
        && lhs.worktreeName == rhs.worktreeName
        && lhs.flow == rhs.flow
        && sameTerminal(lhs.terminal?.key, rhs.terminal?.key)
        && lhs.terminal?.title == rhs.terminal?.title
}

nonisolated func sameAgents(_ lhs: [Agent], _ rhs: [Agent]) -> Bool {
    guard lhs.count == rhs.count else { return false }
    return zip(lhs, rhs).allSatisfy(sameAgent)
}

nonisolated private func sameAgent(_ lhs: Agent, _ rhs: Agent) -> Bool {
    lhs.machine == rhs.machine
        && lhs.pid == rhs.pid
        && lhs.startedAt == rhs.startedAt
        && lhs.harness == rhs.harness
        && lhs.sessionCostMicroUsd == rhs.sessionCostMicroUsd
        && sameTerminal(lhs.terminal, rhs.terminal)
        && lhs.name == rhs.name
        && lhs.flowTitle == rhs.flowTitle
        && lhs.placed == rhs.placed
        && lhs.status == rhs.status
        && lhs.mark == rhs.mark
        && lhs.since == rhs.since
        && lhs.seated == rhs.seated
}

nonisolated func sameMachines(_ lhs: [Machine], _ rhs: [Machine]) -> Bool {
    guard lhs.count == rhs.count else { return false }
    return zip(lhs, rhs).allSatisfy(sameMachine)
}

nonisolated private func sameMachine(_ lhs: Machine, _ rhs: Machine) -> Bool {
    lhs.name == rhs.name
        && lhs.at == rhs.at
        && lhs.reached == rhs.reached
        && samePinnedOrchestrator(lhs.mainOrchestrator, rhs.mainOrchestrator)
        && lhs.tally == rhs.tally
        && sameHeld(lhs.held, rhs.held)
}

nonisolated private func sameHeld(_ lhs: Held, _ rhs: Held) -> Bool {
    switch (lhs, rhs) {
    case (.kept(let left), .kept(let right)):
        return left.count == right.count && zip(left, right).allSatisfy(sameProject)
    case (.unkept(let left), .unkept(let right)):
        return left == right
    case (.untold, .untold):
        return true
    case (.kept, _), (.unkept, _), (.untold, _):
        return false
    }
}

nonisolated private func sameProject(_ lhs: Project, _ rhs: Project) -> Bool {
    lhs.tag == rhs.tag
        && lhs.dir == rhs.dir
        && lhs.missing == rhs.missing
        && samePinnedOrchestrator(lhs.orchestrator, rhs.orchestrator)
        && lhs.tally == rhs.tally
        && sameHolds(lhs.holds, rhs.holds)
}

nonisolated private func sameHolds(_ lhs: Holds, _ rhs: Holds) -> Bool {
    switch (lhs, rhs) {
    case (.folder(let left), .folder(let right)):
        return sameWorktree(left, right)
    case (
        .clone(let leftWorktrees, let leftUnopened), .clone(let rightWorktrees, let rightUnopened)
    ):
        return sameWorktrees(leftWorktrees, rightWorktrees) && leftUnopened == rightUnopened
    case (.untold, .untold):
        return true
    case (.folder, _), (.clone, _), (.untold, _):
        return false
    }
}

nonisolated private func samePinnedOrchestrator(
    _ lhs: PinnedOrchestrator?, _ rhs: PinnedOrchestrator?
) -> Bool {
    switch (lhs, rhs) {
    case (nil, nil):
        return true
    case (let left?, let right?):
        return left.project == right.project
            && left.worktree == right.worktree
            && left.worktreeName == right.worktreeName
            && sameView(left.view, right.view)
    case (nil, _), (_, nil):
        return false
    }
}

nonisolated private func sameWorktrees(_ lhs: [Worktree], _ rhs: [Worktree]) -> Bool {
    guard lhs.count == rhs.count else { return false }
    return zip(lhs, rhs).allSatisfy(sameWorktree)
}

nonisolated private func sameWorktree(_ lhs: Worktree, _ rhs: Worktree) -> Bool {
    lhs.id == rhs.id
        && lhs.name == rhs.name
        && lhs.renamed == rhs.renamed
        && lhs.folder == rhs.folder
        && lhs.checkout == rhs.checkout
        && lhs.seen == rhs.seen
        && sameViews(lhs.views, rhs.views)
        && lhs.flow == rhs.flow
        && lhs.tally == rhs.tally
}

nonisolated private func sameViews(_ lhs: [LuneView], _ rhs: [LuneView]) -> Bool {
    guard lhs.count == rhs.count else { return false }
    return zip(lhs, rhs).allSatisfy(sameView)
}

nonisolated private func sameView(_ lhs: LuneView, _ rhs: LuneView) -> Bool {
    lhs.id == rhs.id
        && sameFound(lhs.found, rhs.found)
        && lhs.name == rhs.name
        && lhs.topic == rhs.topic
        && lhs.command == rhs.command
        && lhs.folder == rhs.folder
        && lhs.stamp == rhs.stamp
        && lhs.orchestrator == rhs.orchestrator
        && lhs.shipLog == rhs.shipLog
}

nonisolated private func sameFound(_ lhs: Found, _ rhs: Found) -> Bool {
    switch (lhs, rhs) {
    case (.key(let left), .key(let right)):
        return sameTerminal(left, right)
    case (.lost, .lost), (.looking, .looking), (.untold, .untold):
        return true
    case (.sleeping(let left), .sleeping(let right)):
        return left == right
    case (.unread(let left), .unread(let right)):
        return left == right
    case (.key, _), (.lost, _), (.looking, _), (.sleeping, _), (.unread, _), (.untold, _):
        return false
    }
}
