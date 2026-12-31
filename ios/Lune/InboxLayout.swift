import LunePhone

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

    fileprivate init(key: InboxProjectKey, agents: [Agent]) {
        precondition(!agents.isEmpty, "inbox project section must contain at least one agent")
        assert(agents.allSatisfy { !$0.waits })
        assert(agents.allSatisfy { InboxProjectKey($0) == key })
        self.key = key
        self.agents = agents
    }
}

nonisolated struct InboxPartition: Sendable {
    let away: [Machine]
    let needs: [Need]
    let waiting: [Agent]
    let projectSections: [InboxProjectSection]
    let hasStaleNeeds: Bool
    let hasStaleAgents: Bool

    var attentionCount: Int {
        needs.count + waiting.count
    }

    static let empty = InboxPartition(
        away: [],
        needs: [],
        waiting: [],
        projectSections: [],
        hasStaleNeeds: false,
        hasStaleAgents: false)

    fileprivate init(
        away: [Machine],
        needs: [Need],
        waiting: [Agent],
        projectSections: [InboxProjectSection],
        hasStaleNeeds: Bool,
        hasStaleAgents: Bool
    ) {
        assert(away.allSatisfy { !$0.reached.isReached })
        assert(waiting.allSatisfy(\.waits))
        if away.isEmpty {
            assert(!hasStaleNeeds)
            assert(!hasStaleAgents)
        }
        if needs.isEmpty {
            assert(!hasStaleNeeds)
        }
        if waiting.isEmpty && projectSections.isEmpty {
            assert(!hasStaleAgents)
        }
        self.away = away
        self.needs = needs
        self.waiting = waiting
        self.projectSections = projectSections
        self.hasStaleNeeds = hasStaleNeeds
        self.hasStaleAgents = hasStaleAgents
    }
}

nonisolated private struct GroupedInboxInputs {
    var machineNames: Set<String> = []
    var allAway: [Machine] = []
    var awayByMachine: [String: [Machine]] = [:]
    var awayNames: Set<String> = []
    var needsByMachine: [String: [Need]] = [:]
    var allWaiting: [Agent] = []
    var waitingByMachine: [String: [Agent]] = [:]
    var allOthers: [Agent] = []

    init(machines: [Machine], needs: [Need], inbox: [Agent]) {
        for machine in machines {
            machineNames.insert(machine.name)
            if !machine.reached.isReached {
                allAway.append(machine)
                awayByMachine[machine.name, default: []].append(machine)
                awayNames.insert(machine.name)
            }
        }
        for need in needs {
            machineNames.insert(need.machine)
            needsByMachine[need.machine, default: []].append(need)
        }
        for agent in inbox {
            machineNames.insert(agent.machine)
            if agent.waits {
                allWaiting.append(agent)
                waitingByMachine[agent.machine, default: []].append(agent)
            } else {
                allOthers.append(agent)
            }
        }
        assert(allWaiting.count + allOthers.count == inbox.count)
    }
}

nonisolated struct InboxLayout: Sendable {
    let all: InboxPartition
    private let byMachine: [String: InboxPartition]

    init(machines: [Machine], needs: [Need], inbox: [Agent]) {
        let grouped = GroupedInboxInputs(machines: machines, needs: needs, inbox: inbox)
        let allSections = Dictionary(grouping: grouped.allOthers, by: InboxProjectKey.init)
            .sorted { $0.key.precedes($1.key) }
            .map { InboxProjectSection(key: $0.key, agents: $0.value) }
        assert(allSections.reduce(0) { $0 + $1.agents.count } == grouped.allOthers.count)

        var sectionsByMachine: [String: [InboxProjectSection]] = [:]
        for section in allSections {
            sectionsByMachine[section.key.machine, default: []].append(section)
        }

        let allHasStaleNeeds = needs.contains { grouped.awayNames.contains($0.machine) }
        let allHasStaleAgents =
            grouped.allWaiting.contains { grouped.awayNames.contains($0.machine) }
            || grouped.allOthers.contains { grouped.awayNames.contains($0.machine) }
        all = InboxPartition(
            away: grouped.allAway,
            needs: needs,
            waiting: grouped.allWaiting,
            projectSections: allSections,
            hasStaleNeeds: allHasStaleNeeds,
            hasStaleAgents: allHasStaleAgents)

        let partitions = Self.machinePartitions(
            grouped: grouped, sectionsByMachine: sectionsByMachine)
        assert(partitions.values.reduce(0) { $0 + $1.waiting.count } == grouped.allWaiting.count)
        assert(partitions.values.reduce(0) { $0 + $1.needs.count } == needs.count)
        assert(partitions.values.reduce(0) { $0 + $1.projectSections.count } == allSections.count)
        byMachine = partitions
    }

    func partition(only machine: String?) -> InboxPartition {
        guard let machine else { return all }
        return byMachine[machine] ?? .empty
    }

    func hiddenAttentionCount(only machine: String?) -> Int {
        guard let machine else { return 0 }
        let total = all.attentionCount
        let visible = partition(only: machine).attentionCount
        assert(visible <= total)
        return max(0, total - visible)
    }

    private static func machinePartitions(
        grouped: GroupedInboxInputs,
        sectionsByMachine: [String: [InboxProjectSection]]
    ) -> [String: InboxPartition] {
        var partitions: [String: InboxPartition] = [:]
        partitions.reserveCapacity(grouped.machineNames.count)
        for name in grouped.machineNames {
            let machineAway = grouped.awayByMachine[name] ?? []
            let machineNeeds = grouped.needsByMachine[name] ?? []
            let machineWaiting = grouped.waitingByMachine[name] ?? []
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
        return partitions
    }
}
