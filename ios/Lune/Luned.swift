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
    @ObservationIgnored private(set) var wires: [Reach] = []
    private let defaults: UserDefaults
    private let visitsPersistence: VisitsPersistence
    private let gatherCompute: @Sendable (GatherInput) -> Model?
    private let startWatch: (Core, Observer) -> Void
    private var gatherer: ModelGatherer<GatherInput, PreparedModel>?
    private var lastReached: [String: Date]
    var ids: [String: UInt64]
    private var visits: Visits
    private var made: UInt64 = 0
    private var watches: UInt64 = 0
    private var watching = false
    var push = LunedPushState()
    @ObservationIgnored private let refreshGate = RefreshGate()
    @ObservationIgnored private let hostRefreshGates = HostRefreshGates()

    convenience init() {
        self.init(defaults: .standard, visitsPersistence: VisitsPersistence())
    }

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
        self.gatherCompute = gatherCompute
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
            compute: gatherCompute,
            isEqual: sameModel,
            extract: { $0.indexed?.model },
            prepare: { previous, next in
                PreparedModel(
                    indexed: next.map(IndexedModel.init),
                    diff: ModelDiff.between(previous, next))
            },
            current: { [weak self] in PreparedModel(indexed: self?.indexed, diff: .none) },
            apply: { [weak self] next in self?.applyModel(next) })
        let initial = wires.isEmpty ? nil : gatherCompute(makeGatherInput())
        applyModel(
            PreparedModel(
                indexed: initial.map(IndexedModel.init),
                diff: ModelDiff.between(nil, initial)))
    }

    nonisolated static func defaultGather(_ input: GatherInput) -> Model? {
        input.watched.isEmpty ? nil : gathered(watched: input.watched, visits: input.visits)
    }

    var model: Model? { indexed?.model }

    var hosts: [String] { reaches.map(\.host) }

    func directReach(via host: String) -> Reached? {
        reaches.first { $0.host == host }?.reached
    }

    @discardableResult
    func add(_ named: String) throws -> String {
        let host = try admitted(named: named, watched: hosts)
        precondition(!hosts.contains(host))
        wires.append(reaching(host))
        syncReaches()
        keep()
        if watching, let added = wires.last { start(added) }
        gatherNow()
        return host
    }

    func remove(_ host: String) {
        guard let index = wires.firstIndex(where: { $0.host == host }) else { return }
        let removed = wires.remove(at: index)
        syncReaches()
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
        syncReaches()
        keep()
        gatherNow()
    }

    func watch() {
        guard !watching else { return }
        watching = true
        watches += 1
        for index in wires.indices {
            if case .refused = wires[index].wire {
                restart(at: index)
            } else {
                start(wires[index])
            }
        }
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
        let old = wires[index]
        if case .watching(let core, _) = old.wire { core.stop() }
        let next = reaching(old.host, last: old.telling)
        assert(next.id > old.id)
        assert(next.host == old.host)
        assert(next.telling === old.telling)
        wires[index] = next
        syncReaches()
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
        syncReaches()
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
        watching = false
        watches += 1
        push.clearAll()
        finishRefreshes()
        for index in wires.indices {
            guard case .watching(let core, let heard) = wires[index].wire else { continue }
            core.stop()
            if case .told = heard { lastReached[wires[index].host] = .now }
            wires[index].wire = .watching(core: core, heard: heard.unwatched)
        }
        syncReaches()
        keep()
        visitsPersistence.flush()
        gatherNow()
    }

    func saw(_ terminal: TerminalKey) {
        visits = visits.noted(terminal: terminal, at: .now)
        visitsPersistence.schedule(visits)
        regather()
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
        startWatch(core, Watcher(luned: self, reach: reach.id, watch: watches))
    }

    private func keep() {
        defaults.set(hosts, forKey: Luned.hostsKey)
        defaults.set(lastReached, forKey: Luned.reachedKey)
        defaults.set(ids.mapValues { NSNumber(value: $0) }, forKey: Luned.idsKey)
    }

    private func syncReaches() {
        assignIfChanged(\.reaches, wires.map(WatchedReach.init))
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
    }

    private func gatherNow() {
        if wires.isEmpty {
            gatherer?.cancel()
            if indexed != nil {
                applyModel(
                    PreparedModel(indexed: nil, diff: ModelDiff.between(indexed?.model, nil)))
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

    fileprivate func changed(_ telling: Telling, of reach: UInt64, in watch: UInt64) {
        hear(reach, in: watch) { host, _ in
            if let id = telling.id(), ids[host] != id {
                ids[host] = id
                keep()
            }
            return .told(telling)
        }
        registerPushIfNeeded(reachId: reach)
    }

    fileprivate func lost(_ why: Explained, of reach: UInt64, in watch: UInt64) {
        hear(reach, in: watch) { host, heard in
            push.clear(host: host)
            switch heard {
            case .reaching(let last):
                return .lost(last, why: why, since: lastReached[host])
            case .stale(let telling):
                return .lost(telling, why: why, since: lastReached[host])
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
        syncReaches()
        regather()
        completeRefresh(reach)
    }
}

nonisolated private final class Watcher: Observer {
    private let luned: Luned
    private let reach: UInt64
    private let watch: UInt64

    init(luned: Luned, reach: UInt64, watch: UInt64) {
        self.luned = luned
        self.reach = reach
        self.watch = watch
    }

    func changed(telling: Telling) {
        Task { @MainActor in luned.changed(telling, of: reach, in: watch) }
    }

    func lost(why: Explained) {
        Task { @MainActor in luned.lost(why, of: reach, in: watch) }
    }
}
