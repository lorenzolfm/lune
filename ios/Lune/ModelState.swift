import Foundation
import LunePhone

struct ProjectSeat: Hashable {
    let machine: String
    let project: UInt64
}

struct WorktreeKey: Hashable {
    let machine: String
    let id: UInt64
}

struct IndexedModel {
    let model: Model
    private let agents: [TerminalID: Agent]
    private let worktrees: [WorktreeKey: Worktree]
    private let machineReached: [String: Bool]

    init(_ model: Model) {
        self.model = model
        agents = IndexedModel.agents(in: model.inbox)
        worktrees = IndexedModel.worktrees(in: model.machines)
        machineReached = IndexedModel.machineReached(in: model.machines)
    }

    func agent(at terminal: TerminalKey) -> Agent? {
        agents[terminal.terminalID]
    }

    func worktree(_ id: UInt64, on machine: String) -> Worktree? {
        worktrees[WorktreeKey(machine: machine, id: id)]
    }

    func isMachineReached(_ machine: String) -> Bool {
        machineReached[machine] ?? false
    }

    private static func agents(in inbox: [Agent]) -> [TerminalID: Agent] {
        var agents: [TerminalID: Agent] = [:]
        agents.reserveCapacity(inbox.count)
        for agent in inbox {
            guard let id = agent.seatedTerminal?.terminalID, agents[id] == nil else { continue }
            agents[id] = agent
        }
        return agents
    }

    private static func worktrees(in machines: [Machine]) -> [WorktreeKey: Worktree] {
        var machinesSeen: Set<String> = []
        var worktrees: [WorktreeKey: Worktree] = [:]
        for machine in machines {
            guard machinesSeen.insert(machine.name).inserted,
                case .kept(let projects) = machine.held
            else { continue }
            for worktree in projects.lazy.flatMap(\.holds.worktrees) {
                let key = WorktreeKey(machine: machine.name, id: worktree.id)
                guard worktrees[key] == nil else { continue }
                worktrees[key] = worktree
            }
        }
        return worktrees
    }

    private static func machineReached(in machines: [Machine]) -> [String: Bool] {
        var reached: [String: Bool] = [:]
        reached.reserveCapacity(machines.count)
        for machine in machines {
            guard reached[machine.name] == nil else { continue }
            reached[machine.name] = machine.reached.isReached
        }
        return reached
    }
}

enum Heard {
    case reaching(Telling?)
    case told(Telling)
    case stale(Telling)
    case lost(Telling?, why: Explained, since: Date?)

    var unwatched: Heard {
        switch self {
        case .reaching: self
        case .told(let telling), .stale(let telling): .stale(telling)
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

    var reached: Reached {
        switch wire {
        case .refused(let why, _, let since): .unreached(why: why, since: since)
        case .watching(_, .lost(_, let why, let since)): .unreached(why: why, since: since)
        case .watching(_, .reaching): .reaching
        case .watching(_, .told), .watching(_, .stale): .reached
        }
    }

    var telling: Telling? {
        switch wire {
        case .refused(_, let last, _), .watching(_, .reaching(let last)): last
        case .watching(_, .told(let telling)), .watching(_, .stale(let telling)): telling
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

nonisolated struct TerminalID: Hashable, Sendable {
    let machine: String
    let visitKey: String

    init(_ terminal: TerminalKey) {
        self.machine = terminal.machine()
        self.visitKey = terminal.visitKey()
    }
}

private final class TerminalIDBox {
    let value: TerminalID

    init(_ value: TerminalID) {
        self.value = value
    }
}

private final class TerminalIDCache {
    static let shared = TerminalIDCache()

    private let boxes = NSMapTable<TerminalKey, TerminalIDBox>(
        keyOptions: [.weakMemory, .objectPointerPersonality],
        valueOptions: [.strongMemory])

    func id(for terminal: TerminalKey) -> TerminalID {
        if let box = boxes.object(forKey: terminal) {
            return box.value
        }
        let box = TerminalIDBox(TerminalID(terminal))
        boxes.setObject(box, forKey: terminal)
        return box.value
    }
}

extension TerminalKey {
    @MainActor var terminalID: TerminalID { TerminalIDCache.shared.id(for: self) }
}

private func sameTerminal(_ lhs: TerminalKey?, _ rhs: TerminalKey?) -> Bool {
    if lhs === rhs {
        return true
    }
    guard let lhs, let rhs else {
        return false
    }
    return lhs.terminalID == rhs.terminalID
}

func sameModel(_ lhs: Model?, _ rhs: Model?) -> Bool {
    switch (lhs, rhs) {
    case (nil, nil):
        return true
    case (let left?, let right?):
        return sameAgents(left.inbox, right.inbox)
            && sameFlows(left.flows, right.flows)
            && sameNeeds(left.needs, right.needs)
            && sameMachines(left.machines, right.machines)
            && left.subscriptions == right.subscriptions
    case (nil, _), (_, nil):
        return false
    }
}

private func sameNeeds(_ lhs: [Need], _ rhs: [Need]) -> Bool {
    guard lhs.count == rhs.count else { return false }
    return zip(lhs, rhs).allSatisfy(sameNeed)
}

private func sameNeed(_ lhs: Need, _ rhs: Need) -> Bool {
    lhs.id == rhs.id
        && lhs.machine == rhs.machine
        && lhs.project == rhs.project
        && lhs.what == rhs.what
        && lhs.action == rhs.action
        && lhs.since == rhs.since
        && sameTerminal(lhs.terminal, rhs.terminal)
}

private func sameFlows(_ lhs: [FlowEntry], _ rhs: [FlowEntry]) -> Bool {
    guard lhs.count == rhs.count else { return false }
    return zip(lhs, rhs).allSatisfy(sameFlow)
}

private func sameFlow(_ lhs: FlowEntry, _ rhs: FlowEntry) -> Bool {
    lhs.machine == rhs.machine
        && lhs.project == rhs.project
        && lhs.worktree == rhs.worktree
        && lhs.worktreeName == rhs.worktreeName
        && lhs.flow == rhs.flow
        && sameTerminal(lhs.terminal?.key, rhs.terminal?.key)
        && lhs.terminal?.title == rhs.terminal?.title
}

private func sameAgents(_ lhs: [Agent], _ rhs: [Agent]) -> Bool {
    guard lhs.count == rhs.count else { return false }
    return zip(lhs, rhs).allSatisfy(sameAgent)
}

private func sameAgent(_ lhs: Agent, _ rhs: Agent) -> Bool {
    lhs.machine == rhs.machine
        && lhs.pid == rhs.pid
        && lhs.startedAt == rhs.startedAt
        && lhs.harness == rhs.harness
        && lhs.sessionCostMicroUsd == rhs.sessionCostMicroUsd
        && sameTerminal(lhs.terminal, rhs.terminal)
        && lhs.name == rhs.name
        && lhs.placed == rhs.placed
        && lhs.status == rhs.status
        && lhs.mark == rhs.mark
        && lhs.since == rhs.since
        && lhs.seated == rhs.seated
}

private func sameMachines(_ lhs: [Machine], _ rhs: [Machine]) -> Bool {
    guard lhs.count == rhs.count else { return false }
    return zip(lhs, rhs).allSatisfy(sameMachine)
}

private func sameMachine(_ lhs: Machine, _ rhs: Machine) -> Bool {
    lhs.name == rhs.name
        && lhs.at == rhs.at
        && lhs.reached == rhs.reached
        && lhs.mainOrchestrator == rhs.mainOrchestrator
        && lhs.tally == rhs.tally
        && sameHeld(lhs.held, rhs.held)
}

private func sameHeld(_ lhs: Held, _ rhs: Held) -> Bool {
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

private func sameProject(_ lhs: Project, _ rhs: Project) -> Bool {
    lhs.tag == rhs.tag
        && lhs.dir == rhs.dir
        && lhs.missing == rhs.missing
        && lhs.orchestrator == rhs.orchestrator
        && lhs.tally == rhs.tally
        && sameHolds(lhs.holds, rhs.holds)
}

private func sameHolds(_ lhs: Holds, _ rhs: Holds) -> Bool {
    switch (lhs, rhs) {
    case (.folder(let left), .folder(let right)):
        return left == right
    case (
        .clone(let leftWorktrees, let leftUnopened), .clone(let rightWorktrees, let rightUnopened)
    ):
        return leftWorktrees == rightWorktrees && leftUnopened == rightUnopened
    case (.untold, .untold):
        return true
    case (.folder, _), (.clone, _), (.untold, _):
        return false
    }
}
