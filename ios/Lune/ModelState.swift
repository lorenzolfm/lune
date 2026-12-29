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

nonisolated struct InboxProjectKey: Hashable, Sendable {
    let machine: String
    let project: ProjectTag?

    init(_ agent: Agent) {
        machine = agent.machine
        project = agent.placed?.project
    }

    func precedes(_ other: Self) -> Bool {
        (project?.name ?? "", machine, project?.id ?? 0)
            < (other.project?.name ?? "", other.machine, other.project?.id ?? 0)
    }
}

nonisolated struct InboxProjectSection: Sendable {
    let key: InboxProjectKey
    let agents: [Agent]
}

nonisolated struct InboxPartition: Sendable {
    let away: [Machine]
    let needs: [Need]
    let waiting: [Agent]
    let projectSections: [InboxProjectSection]
    let hasStaleNeeds: Bool
    let hasStaleAgents: Bool

    static let empty = InboxPartition(
        away: [],
        needs: [],
        waiting: [],
        projectSections: [],
        hasStaleNeeds: false,
        hasStaleAgents: false)
}

nonisolated struct InboxLayout: Sendable {
    let all: InboxPartition
    private let byMachine: [String: InboxPartition]

    init(machines: [Machine], needs: [Need], inbox: [Agent]) {
        var machineNames: Set<String> = []
        var allAway: [Machine] = []
        var awayByMachine: [String: [Machine]] = [:]
        var awayNames: Set<String> = []
        for machine in machines {
            machineNames.insert(machine.name)
            if !machine.reached.isReached {
                allAway.append(machine)
                awayByMachine[machine.name, default: []].append(machine)
                awayNames.insert(machine.name)
            }
        }

        var needsByMachine: [String: [Need]] = [:]
        for need in needs {
            machineNames.insert(need.machine)
            needsByMachine[need.machine, default: []].append(need)
        }

        var allWaiting: [Agent] = []
        var waitingByMachine: [String: [Agent]] = [:]
        var allOthers: [Agent] = []
        for agent in inbox {
            machineNames.insert(agent.machine)
            if agent.waits {
                allWaiting.append(agent)
                waitingByMachine[agent.machine, default: []].append(agent)
            } else {
                allOthers.append(agent)
            }
        }

        let allSections = Dictionary(grouping: allOthers, by: InboxProjectKey.init)
            .sorted { $0.key.precedes($1.key) }
            .map { InboxProjectSection(key: $0.key, agents: $0.value) }

        var sectionsByMachine: [String: [InboxProjectSection]] = [:]
        for section in allSections {
            sectionsByMachine[section.key.machine, default: []].append(section)
        }

        let allHasStaleNeeds = needs.contains { awayNames.contains($0.machine) }
        let allHasStaleAgents =
            allWaiting.contains { awayNames.contains($0.machine) }
            || allOthers.contains { awayNames.contains($0.machine) }
        all = InboxPartition(
            away: allAway,
            needs: needs,
            waiting: allWaiting,
            projectSections: allSections,
            hasStaleNeeds: allHasStaleNeeds,
            hasStaleAgents: allHasStaleAgents)

        var partitions: [String: InboxPartition] = [:]
        partitions.reserveCapacity(machineNames.count)
        for name in machineNames {
            let machineAway = awayByMachine[name] ?? []
            let machineNeeds = needsByMachine[name] ?? []
            let machineWaiting = waitingByMachine[name] ?? []
            let machineSections = sectionsByMachine[name] ?? []
            let isAway = !machineAway.isEmpty
            partitions[name] = InboxPartition(
                away: machineAway,
                needs: machineNeeds,
                waiting: machineWaiting,
                projectSections: machineSections,
                hasStaleNeeds: isAway && !machineNeeds.isEmpty,
                hasStaleAgents: isAway && (!machineWaiting.isEmpty || !machineSections.isEmpty))
        }
        byMachine = partitions
    }

    func partition(only machine: String?) -> InboxPartition {
        guard let machine else { return all }
        return byMachine[machine] ?? .empty
    }
}

nonisolated struct IndexedModel: Sendable {
    let model: Model
    let inboxLayout: InboxLayout
    let waitingBadgeCount: Int
    let flowsBadgeCount: Int
    private let agents: [TerminalID: Agent]
    fileprivate let worktrees: [WorktreeKey: Worktree]
    private let reachedByMachine: [String: Reached]

    init(_ model: Model) {
        self.model = model
        let layout = InboxLayout(machines: model.machines, needs: model.needs, inbox: model.inbox)
        inboxLayout = layout
        waitingBadgeCount = model.needs.count + layout.all.waiting.count
        flowsBadgeCount = model.flows.count { $0.flow.state.waits() }
        agents = IndexedModel.agents(in: model.inbox)
        worktrees = IndexedModel.worktrees(in: model.machines)
        reachedByMachine = IndexedModel.reachedByMachine(in: model.machines)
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
}

nonisolated struct InboxSlice: Equatable, Sendable {
    let inbox: [Agent]
    let needs: [Need]
    let machines: [Machine]
    let launchWarnings: [LaunchWarning]
    let layout: InboxLayout
    private let worktrees: [WorktreeKey: Worktree]

    init(_ indexed: IndexedModel) {
        inbox = indexed.model.inbox
        needs = indexed.model.needs
        machines = indexed.model.machines
        launchWarnings = indexed.model.launchWarnings
        layout = indexed.inboxLayout
        worktrees = indexed.worktrees
    }

    func worktree(_ id: UInt64, on machine: String) -> Worktree? {
        worktrees[WorktreeKey(machine: machine, id: id)]
    }

    static func == (lhs: Self, rhs: Self) -> Bool {
        sameAgents(lhs.inbox, rhs.inbox)
            && sameNeeds(lhs.needs, rhs.needs)
            && sameMachines(lhs.machines, rhs.machines)
            && lhs.launchWarnings == rhs.launchWarnings
    }
}

nonisolated struct TreeSlice: Equatable, Sendable {
    let machines: [Machine]

    init(_ model: Model) {
        machines = model.machines
    }

    static func == (lhs: Self, rhs: Self) -> Bool {
        sameMachines(lhs.machines, rhs.machines)
    }
}

nonisolated struct FlowsSlice: Equatable, Sendable {
    let flows: [FlowEntry]
    let machines: [Machine]

    init(_ model: Model) {
        flows = model.flows
        machines = model.machines
    }

    static func == (lhs: Self, rhs: Self) -> Bool {
        sameFlows(lhs.flows, rhs.flows) && sameMachines(lhs.machines, rhs.machines)
    }
}

nonisolated struct UsageSlice: Equatable, Sendable {
    let subscriptions: [Subscription]
    let inbox: [Agent]
    let machines: [Machine]

    init(_ model: Model) {
        subscriptions = model.subscriptions
        inbox = model.inbox
        machines = model.machines
    }

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.subscriptions == rhs.subscriptions
            && sameAgents(lhs.inbox, rhs.inbox)
            && sameMachines(lhs.machines, rhs.machines)
    }
}

struct WatchedReach: Identifiable, Equatable {
    let host: String
    let reached: Reached

    var id: String { host }

    init(host: String, reached: Reached) {
        self.host = host
        self.reached = reached
    }

    init(_ reach: Reach) {
        self.init(host: reach.host, reached: reach.reached)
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
    switch (lhs, rhs) {
    case (nil, nil):
        return true
    case (let left?, let right?):
        return sameAgents(left.inbox, right.inbox)
            && sameFlows(left.flows, right.flows)
            && sameNeeds(left.needs, right.needs)
            && sameMachines(left.machines, right.machines)
            && left.subscriptions == right.subscriptions
            && left.launchWarnings == right.launchWarnings
    case (nil, _), (_, nil):
        return false
    }
}

nonisolated private func sameNeeds(_ lhs: [Need], _ rhs: [Need]) -> Bool {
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

nonisolated private func sameFlows(_ lhs: [FlowEntry], _ rhs: [FlowEntry]) -> Bool {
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

nonisolated private func sameAgents(_ lhs: [Agent], _ rhs: [Agent]) -> Bool {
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

nonisolated private func sameMachines(_ lhs: [Machine], _ rhs: [Machine]) -> Bool {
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
