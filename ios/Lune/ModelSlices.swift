import Foundation
import LunePhone

enum SeenTerminal: Equatable {
    case news(Date)
    case read
    case unknown

    init(stamp: Stamp?) {
        if let stamp, stamp.mark.isNews, let since = stamp.since {
            self = .news(since)
        } else {
            self = .read
        }
    }

    func visitDate(now: Date = .now) -> Date? {
        switch self {
        case .news(let since): since
        case .read: nil
        case .unknown: now
        }
    }
}

nonisolated struct IndexedModel: Sendable {
    let model: Model
    let inboxLayout: InboxLayout
    let waitingBadgeCount: Int
    let flowsBadgeCount: Int
    fileprivate let agents: [TerminalID: Agent]
    fileprivate let worktrees: [WorktreeKey: Worktree]
    fileprivate let reachedByMachine: [String: Reached]

    init(_ model: Model) {
        self.init(model, reusing: nil, diff: .all)
    }

    fileprivate init(_ model: Model, reusing previous: IndexedModel?, diff: ModelDiff) {
        self.model = model
        let reuseLayout =
            previous != nil && !diff.inboxChanged && !diff.needsChanged && !diff.machinesChanged
        let layout: InboxLayout
        if reuseLayout, let previous {
            layout = previous.inboxLayout
            waitingBadgeCount = previous.waitingBadgeCount
        } else {
            layout = InboxLayout(machines: model.machines, needs: model.needs, inbox: model.inbox)
            waitingBadgeCount = model.needs.count + layout.all.waiting.count
        }
        inboxLayout = layout
        flowsBadgeCount =
            if let previous, !diff.flowsChanged {
                previous.flowsBadgeCount
            } else {
                model.flows.count { $0.flow.state.waits() }
            }
        agents =
            if let previous, !diff.inboxChanged {
                previous.agents
            } else {
                IndexedModel.agents(in: model.inbox)
            }
        worktrees =
            if let previous, !diff.machinesChanged {
                previous.worktrees
            } else {
                IndexedModel.worktrees(in: model.machines)
            }
        reachedByMachine =
            if let previous, !diff.machinesChanged {
                previous.reachedByMachine
            } else {
                IndexedModel.reachedByMachine(in: model.machines)
            }
        assert(waitingBadgeCount == model.needs.count + inboxLayout.all.waiting.count)
        assert(flowsBadgeCount >= 0)
        assert(flowsBadgeCount <= model.flows.count)
    }

    func agent(at terminal: TerminalKey) -> Agent? {
        agents[terminal.terminalID]
    }

    func worktree(_ id: UInt64, on machine: String) -> Worktree? {
        worktrees[WorktreeKey(machine: machine, id: id)]
    }

    func reached(_ machine: String) -> Reached? {
        reachedByMachine[machine]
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

    private static func reachedByMachine(in machines: [Machine]) -> [String: Reached] {
        var reached: [String: Reached] = [:]
        reached.reserveCapacity(machines.count)
        for machine in machines {
            guard reached[machine.name] == nil else { continue }
            reached[machine.name] = machine.reached
        }
        return reached
    }
}

nonisolated struct ModelDiff: Equatable, Sendable {
    let inboxChanged: Bool
    let flowsChanged: Bool
    let needsChanged: Bool
    let machinesChanged: Bool
    let subscriptionsChanged: Bool
    let launchWarningsChanged: Bool

    static let none = ModelDiff(
        inboxChanged: false,
        flowsChanged: false,
        needsChanged: false,
        machinesChanged: false,
        subscriptionsChanged: false,
        launchWarningsChanged: false)

    static let all = ModelDiff(
        inboxChanged: true,
        flowsChanged: true,
        needsChanged: true,
        machinesChanged: true,
        subscriptionsChanged: true,
        launchWarningsChanged: true)

    var hasChanges: Bool {
        inboxChanged || flowsChanged || needsChanged || machinesChanged
            || subscriptionsChanged || launchWarningsChanged
    }

    var affectsInboxSlice: Bool {
        inboxChanged || needsChanged || machinesChanged || launchWarningsChanged
    }

    var affectsTreeSlice: Bool {
        machinesChanged
    }

    var affectsFlowsSlice: Bool {
        flowsChanged || machinesChanged
    }

    var affectsUsageSlice: Bool {
        subscriptionsChanged || inboxChanged || machinesChanged
    }

    static func between(_ lhs: Model?, _ rhs: Model?) -> ModelDiff {
        switch (lhs, rhs) {
        case (nil, nil):
            return .none
        case (let left?, let right?):
            return ModelDiff(
                inboxChanged: !sameAgents(left.inbox, right.inbox),
                flowsChanged: !sameFlows(left.flows, right.flows),
                needsChanged: !sameNeeds(left.needs, right.needs),
                machinesChanged: !sameMachines(left.machines, right.machines),
                subscriptionsChanged: left.subscriptions != right.subscriptions,
                launchWarningsChanged: left.launchWarnings != right.launchWarnings)
        case (nil, _), (_, nil):
            return .all
        }
    }
}

nonisolated struct PreparedModel: Sendable {
    let indexed: IndexedModel?
    let diff: ModelDiff

    private init(indexed: IndexedModel?, diff: ModelDiff) {
        assert(diff.hasChanges)
        if indexed == nil {
            assert(diff == .all)
        }
        self.indexed = indexed
        self.diff = diff
    }

    static func prepare(previous: IndexedModel?, next: Model?) -> PreparedModel? {
        let diff = ModelDiff.between(previous?.model, next)
        guard diff.hasChanges else { return nil }
        let indexed = next.map { IndexedModel($0, reusing: previous, diff: diff) }
        return PreparedModel(indexed: indexed, diff: diff)
    }
}

nonisolated private final class SliceIdentity: Sendable {}

nonisolated struct InboxSlice: Equatable, Sendable {
    let inbox: [Agent]
    let needs: [Need]
    let machines: [Machine]
    let launchWarnings: [LaunchWarning]
    let layout: InboxLayout
    private let identity = SliceIdentity()
    private let agents: [TerminalID: Agent]
    private let worktrees: [WorktreeKey: Worktree]
    private let reachedByMachine: [String: Reached]

    init(_ indexed: IndexedModel) {
        inbox = indexed.model.inbox
        needs = indexed.model.needs
        machines = indexed.model.machines
        launchWarnings = indexed.model.launchWarnings
        layout = indexed.inboxLayout
        agents = indexed.agents
        worktrees = indexed.worktrees
        reachedByMachine = indexed.reachedByMachine
    }

    func hasSeatedAgent(at terminal: TerminalKey) -> Bool {
        agents[terminal.terminalID] != nil
    }

    func isMachineReached(_ machine: String) -> Bool {
        reachedByMachine[machine]?.isReached ?? false
    }

    func worktree(_ id: UInt64, on machine: String) -> Worktree? {
        worktrees[WorktreeKey(machine: machine, id: id)]
    }

    static func == (lhs: Self, rhs: Self) -> Bool {
        if lhs.identity === rhs.identity {
            return true
        }
        return sameAgents(lhs.inbox, rhs.inbox)
            && sameNeeds(lhs.needs, rhs.needs)
            && sameMachines(lhs.machines, rhs.machines)
            && lhs.launchWarnings == rhs.launchWarnings
    }
}

nonisolated struct TreeSlice: Equatable, Sendable {
    let machines: [Machine]
    private let identity = SliceIdentity()

    init(_ model: Model) {
        machines = model.machines
    }

    static func == (lhs: Self, rhs: Self) -> Bool {
        if lhs.identity === rhs.identity {
            return true
        }
        return sameMachines(lhs.machines, rhs.machines)
    }
}

nonisolated struct FlowsSlice: Equatable, Sendable {
    let flows: [FlowEntry]
    let machines: [Machine]
    private let identity = SliceIdentity()

    init(_ model: Model) {
        flows = model.flows
        machines = model.machines
    }

    static func == (lhs: Self, rhs: Self) -> Bool {
        if lhs.identity === rhs.identity {
            return true
        }
        return sameFlows(lhs.flows, rhs.flows) && sameMachines(lhs.machines, rhs.machines)
    }
}

nonisolated struct UsageSlice: Equatable, Sendable {
    let subscriptions: [Subscription]
    let inbox: [Agent]
    let machines: [Machine]
    private let identity = SliceIdentity()

    init(_ model: Model) {
        subscriptions = model.subscriptions
        inbox = model.inbox
        machines = model.machines
    }

    static func == (lhs: Self, rhs: Self) -> Bool {
        if lhs.identity === rhs.identity {
            return true
        }
        return lhs.subscriptions == rhs.subscriptions
            && sameAgents(lhs.inbox, rhs.inbox)
            && sameMachines(lhs.machines, rhs.machines)
    }
}

@MainActor
extension IndexedModel {
    func seenTerminal(at terminal: TerminalKey) -> SeenTerminal {
        if let agent = agents[terminal.terminalID] {
            if agent.mark.isNews, let since = agent.since {
                return .news(since)
            }
            return .read
        }
        guard let view = terminalView(at: terminal.terminalID) else {
            return .unknown
        }
        return SeenTerminal(stamp: view.stamp)
    }

    private func terminalView(at target: TerminalID) -> LuneView? {
        for machine in model.machines where machine.name == target.machine {
            if let found = IndexedModel.terminalView(at: target, in: machine) {
                return found
            }
        }
        return nil
    }

    private static func terminalView(at target: TerminalID, in machine: Machine) -> LuneView? {
        if let orch = machine.mainOrchestrator, orch.view.key?.terminalID == target {
            return orch.view
        }
        guard case .kept(let projects) = machine.held else { return nil }
        for project in projects {
            if let found = terminalView(at: target, in: project) {
                return found
            }
        }
        return nil
    }

    private static func terminalView(at target: TerminalID, in project: Project) -> LuneView? {
        if let orch = project.orchestrator, orch.view.key?.terminalID == target {
            return orch.view
        }
        for worktree in project.holds.worktrees {
            if let view = worktree.views.first(where: { $0.key?.terminalID == target }) {
                return view
            }
        }
        return nil
    }
}
