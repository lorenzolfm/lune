import Foundation
import LunePhone
import Observation

@Observable
@MainActor
final class Luned: OvernightQueueFetching {
    private static let hostsKey = "hosts"
    private static let hostKey = "host"
    private static let reachedKey = "reached"
    private static let idsKey = "ids"
    private static let refreshTimeout: Duration = .seconds(10)

    private(set) var reaches: [WatchedReach] = []
    private(set) var indexed: IndexedModel?
    private(set) var inboxSlice: InboxSlice?
    private(set) var treeSlice: TreeSlice?
    private(set) var flowsSlice: FlowsSlice?
    private(set) var usageSlice: UsageSlice?
    private(set) var hasModel = false
    private(set) var waitingBadgeCount = 0
    private(set) var flowsBadgeCount = 0
    private(set) var machineReaches: [MachineReach] = []
    @ObservationIgnored private(set) var wires: [Reach] = [] {
        didSet { syncReaches() }
    }
    private let defaults: UserDefaults
    private let visitsPersistence: VisitsPersistence
    private let startWatch: (Core, Observer) -> Void
    private var gatherer: ModelGatherer<GatherInput, PreparedModel>?
    private var lastReached: [String: Date]
    var ids: [String: UInt64]
    private var visits: Visits
    private var made: UInt64 = 0
    private var watches: UInt64 = 0
    private var watchState: WatchState = .idle
    private var watching: Bool { watchState == .watching }
    var push = LunedPushState()
    @ObservationIgnored private let refreshGate = RefreshGate()
    @ObservationIgnored private let hostRefreshGates = HostRefreshGates()

    init(
        defaults: UserDefaults,
        visitsPersistence: VisitsPersistence,
        gatherWindow: Duration = .milliseconds(75),
        initialVisits: Visits? = nil,
        gatherCompute: @escaping @Sendable (GatherInput) -> Model? = Luned.defaultGather,
        startWatch: @escaping (Core, Observer) -> Void = { $0.watch(observer: $1) }
    ) {
        self.defaults = defaults
        self.visitsPersistence = visitsPersistence
        self.startWatch = startWatch
        let hosts = watchable(
            kept: defaults.stringArray(forKey: Luned.hostsKey)
                ?? defaults.string(forKey: Luned.hostKey).map { [$0] } ?? [])
        lastReached = (defaults.dictionary(forKey: Luned.reachedKey) ?? [:]).compactMapValues {
            $0 as? Date
        }
        ids = (defaults.dictionary(forKey: Luned.idsKey) ?? [:]).compactMapValues {
            ($0 as? NSNumber)?.uint64Value
        }
        visits = initialVisits ?? VisitsPersistence.load(from: defaults)
        wires = hosts.map { reaching($0) }
        syncReaches()
        gatherer = ModelGatherer(
            window: gatherWindow,
            current: { [weak self] in self?.indexed },
            produce: { input, previous in
                PreparedModel.prepare(previous: previous, next: gatherCompute(input))
            },
            apply: { [weak self] next in self?.applyModel(next) })
        let initial = wires.isEmpty ? nil : gatherCompute(makeGatherInput())
        if let prepared = PreparedModel.prepare(previous: nil, next: initial) {
            applyModel(prepared)
        }
    }

    @discardableResult
    func add(_ named: String) throws -> String {
        let host = try admitted(named: named, watched: hosts)
        precondition(!hosts.contains(host))
        wires.append(reaching(host))
        keep()
        if watching, let added = wires.last { start(added) }
        gatherNow()
        return host
    }

    func remove(_ host: String) {
        guard let index = wires.firstIndex(where: { $0.host == host }) else { return }
        let removed = wires.remove(at: index)
        stopAndUnregisterPush(removed)
        completeRefresh(removed.id)
        lastReached[host] = nil
        ids[host] = nil
        keep()
        gatherNow()
    }

    func order(_ hosts: [String]) {
        precondition(Set(hosts) == Set(self.hosts) && hosts.count == wires.count)
        wires = hosts.compactMap { host in wires.first { $0.host == host } }
        keep()
        gatherNow()
    }

    func watch() {
        guard watchState != .watching else { return }
        let resuming = watchState == .paused
        let beforeWatches = watches
        watchState = .watching
        watches += 1
        for index in wires.indices {
            if resuming || wires[index].isRefused {
                restart(at: index)
            } else {
                start(wires[index])
            }
        }
        assert(watchState == .watching)
        assert(watches > beforeWatches)
        gatherNow()
    }

    @discardableResult
    func reconnect(_ host: String) -> Bool {
        guard watching, let index = wires.firstIndex(where: { $0.host == host }),
            case .unreached = wires[index].reached
        else { return false }
        restart(at: index)
        gatherNow()
        return true
    }

    func refresh(via host: String) {
        _ = renewed(host)
    }

    @discardableResult
    func refreshHost(
        via host: String, timeout: Duration = Luned.refreshTimeout
    ) async -> HostRefreshOutcome {
        guard !Task.isCancelled, let reach = renewed(host), case .watching = reach.wire
        else { return .aborted }
        let watchGeneration = watches
        await hostRefreshGates.wait(for: reach.id, timeout: timeout)
        await waitForGather()
        return !Task.isCancelled && watching && watches == watchGeneration ? .settled : .aborted
    }

    private func renewed(_ host: String) -> Reach? {
        precondition(!host.isEmpty)
        guard watching, let index = wires.firstIndex(where: { $0.host == host }) else {
            return nil
        }
        switch wires[index].reached {
        case .unreached:
            restart(at: index)
            gatherNow()
        case .reaching:
            break
        case .reached:
            reissue(at: index)
        }
        return wires[index]
    }

    private func restart(at index: Int) {
        precondition(watching)
        precondition(wires.indices.contains(index))
        let old = wires[index]
        if case .watching(let core, _) = old.wire { core.stop() }
        let next = reaching(old.host, last: old.telling)
        assert(next.id > old.id)
        assert(next.host == old.host)
        assert(next.telling === old.telling)
        wires[index] = next
        completeRefresh(old.id)
        start(next)
    }

    private func reissue(at index: Int) {
        precondition(watching)
        precondition(wires.indices.contains(index))
        let old = wires[index]
        guard case .watching(let core, let heard) = old.wire else {
            assertionFailure("a reached host must hold a watching wire")
            return
        }
        made += 1
        let next = Reach(id: made, host: old.host, wire: .watching(core: core, heard: heard))
        assert(next.id > old.id)
        assert(next.host == old.host)
        assert(next.reached.isReached)
        wires[index] = next
        completeRefresh(old.id)
        start(next)
    }

    func refresh() async {
        guard watching, !refreshGate.isPending, !Task.isCancelled else { return }
        let allReached = wires.allSatisfy { $0.reached.isReached }
        if allReached { watches += 1 }
        var remaining: Set<UInt64> = []
        for index in wires.indices {
            switch wires[index].reached {
            case .unreached:
                restart(at: index)
            case .reaching:
                break
            case .reached:
                guard allReached else { continue }
                start(wires[index])
            }
            if case .watching = wires[index].wire {
                remaining.insert(wires[index].id)
            }
        }
        if !allReached { gatherNow() }
        guard !remaining.isEmpty else { return }
        assert(remaining.count <= wires.count)
        await refreshGate.wait(for: remaining, timeout: Luned.refreshTimeout)
    }

    func unwatch() {
        if watchState == .watching { watchState = .paused }
        watches += 1
        push.clearAll()
        finishRefreshes()
        var updated = wires
        for index in updated.indices {
            guard case .watching(let core, let heard) = updated[index].wire else { continue }
            core.stop()
            if case .told = heard { lastReached[updated[index].host] = .now }
            updated[index].wire = .watching(core: core, heard: heard.unwatched)
        }
        wires = updated
        assert(watchState != .watching)
        assert(reaches.allSatisfy { !$0.reached.isReached })
        keep()
        visitsPersistence.flush()
        gatherNow()
    }

    func saw(_ terminal: TerminalKey) {
        let at = endedAt(terminal) ?? .now
        visits = visits.noted(terminal: terminal, at: at)
        visitsPersistence.schedule(visits)
        regather()
    }

    private func endedAt(_ terminal: TerminalKey) -> Date? {
        guard let indexed else { return nil }
        if let agent = indexed.agent(at: terminal), agent.mark.isNews, let since = agent.since {
            return since
        }
        let target = terminal.terminalID
        for machine in indexed.model.machines where machine.name == target.machine {
            if let orch = machine.mainOrchestrator,
                orch.view.key?.terminalID == target,
                let stamp = orch.view.stamp,
                stamp.mark.isNews,
                let since = stamp.since
            {
                return since
            }
            guard case .kept(let projects) = machine.held else { continue }
            for project in projects {
                if let orch = project.orchestrator,
                    orch.view.key?.terminalID == target,
                    let stamp = orch.view.stamp,
                    stamp.mark.isNews,
                    let since = stamp.since
                {
                    return since
                }
                for worktree in project.holds.worktrees {
                    for view in worktree.views where view.key?.terminalID == target {
                        if let stamp = view.stamp, stamp.mark.isNews, let since = stamp.since {
                            return since
                        }
                    }
                }
            }
        }
        return nil
    }

    func waitForGather() async {
        await gatherer?.waitForIdle()
    }
}

extension Luned {
    private func reaching(_ host: String, last: Telling? = nil) -> Reach {
        precondition(!host.isEmpty)
        made += 1
        do {
            return Reach(
                id: made, host: host,
                wire: .watching(core: try Core(host: host), heard: .reaching(last)))
        } catch {
            return Reach(
                id: made, host: host,
                wire: .refused(why: Explained(error), last: last, since: lastReached[host]))
        }
    }

    private func completeRefresh(_ id: UInt64) {
        refreshGate.complete(id)
        hostRefreshGates.complete(id)
    }

    private func finishRefreshes() {
        refreshGate.finish()
        hostRefreshGates.finish()
    }

    private func start(_ reach: Reach) {
        guard case .watching(let core, _) = reach.wire else { return }
        let reachId = reach.id
        let watch = watches
        startWatch(
            core,
            ReachWatcher(
                onChanged: { [weak self] in self?.changed($0, of: reachId, in: watch) },
                onLost: { [weak self] in self?.lost($0, of: reachId, in: watch) }))
    }

    private func keep() {
        defaults.set(hosts, forKey: Luned.hostsKey)
        defaults.set(lastReached, forKey: Luned.reachedKey)
        defaults.set(ids.mapValues { NSNumber(value: $0) }, forKey: Luned.idsKey)
    }

    private func syncReaches() {
        let projected = wires.map(WatchedReach.init)
        assignIfChanged(\.reaches, projected)
        assert(reaches.count == wires.count)
        assert(reaches == projected)
    }

    private func makeGatherInput() -> GatherInput {
        GatherInput(
            watched: wires.map { $0.watched(known: ids[$0.host]) },
            visits: visits)
    }

    private func assignIfChanged<Value: Equatable>(
        _ target: ReferenceWritableKeyPath<Luned, Value>, _ next: Value
    ) {
        if self[keyPath: target] != next {
            self[keyPath: target] = next
        }
    }

    private func applyModel(_ prepared: PreparedModel) {
        assert(prepared.diff.hasChanges)
        let next = prepared.indexed
        let model = next?.model
        let diff = prepared.diff
        indexed = next
        assignIfChanged(\.hasModel, model != nil)
        assignIfChanged(\.waitingBadgeCount, next?.waitingBadgeCount ?? 0)
        assignIfChanged(\.flowsBadgeCount, next?.flowsBadgeCount ?? 0)
        if diff.machinesChanged {
            assignIfChanged(\.machineReaches, model?.machines.map(MachineReach.init) ?? [])
        }
        if diff.affectsInboxSlice {
            inboxSlice = next.map(InboxSlice.init)
        }
        if diff.affectsTreeSlice {
            treeSlice = model.map(TreeSlice.init)
        }
        if diff.affectsFlowsSlice {
            flowsSlice = model.map(FlowsSlice.init)
        }
        if diff.affectsUsageSlice {
            usageSlice = model.map(UsageSlice.init)
        }
        assertModelInvariants()
    }

    private func gatherNow() {
        if wires.isEmpty {
            gatherer?.cancel()
            if let prepared = PreparedModel.prepare(previous: indexed, next: nil) {
                applyModel(prepared)
            }
            return
        }
        gatherer?.runNow(makeGatherInput())
    }

    private func regather() {
        gatherer?.schedule { [weak self] in
            self?.makeGatherInput() ?? GatherInput(watched: [], visits: Visits.kept(visits: []))
        }
    }

    private func changed(_ telling: Telling, of reach: UInt64, in watch: UInt64) {
        hear(reach, in: watch) { host, _ in
            if let id = telling.id(), ids[host] != id {
                ids[host] = id
                keep()
            }
            return .told(telling)
        }
        registerPushIfNeeded(reachId: reach)
    }

    private func lost(_ why: Explained, of reach: UInt64, in watch: UInt64) {
        hear(reach, in: watch) { host, heard in
            push.clear(host: host)
            switch heard {
            case .reaching(let last):
                return .lost(last, why: why, since: lastReached[host])
            case .told(let telling):
                let since = Date.now
                lastReached[host] = since
                keep()
                return .lost(telling, why: why, since: since)
            case .lost(let telling, _, let since):
                return .lost(telling, why: why, since: since)
            }
        }
    }

    private func hear(_ reach: UInt64, in watch: UInt64, _ hearing: (String, Heard) -> Heard) {
        precondition(watch <= watches)
        guard watch == watches, let index = wires.firstIndex(where: { $0.id == reach }),
            case .watching(let core, let heard) = wires[index].wire
        else { return }
        wires[index].wire = .watching(core: core, heard: hearing(wires[index].host, heard))
        regather()
        completeRefresh(reach)
    }
}
