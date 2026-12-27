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

    private(set) var reaches: [Reach] = []
    private(set) var indexed: IndexedModel?
    private(set) var hasModel = false
    private(set) var waitingBadgeCount = 0
    private(set) var flowsBadgeCount = 0
    private(set) var machineReaches: [MachineReach] = []
    private let defaults: UserDefaults
    private let visitsPersistence: VisitsPersistence
    private let gatherCompute: @Sendable (GatherInput) -> Model?
    private let startWatch: (Core, Observer) -> Void
    private var gatherer: ModelGatherer<GatherInput, Model?>?
    private var lastReached: [String: Date]
    private var ids: [String: UInt64]
    private var visits: Visits
    private var made: UInt64 = 0
    private var watches: UInt64 = 0
    private var watching = false
    private var pushRegistration: (token: String, environment: PushEnvironment, bundleId: String)?
    private var registeredPushTokens: [String: String] = [:]
    @ObservationIgnored private let refreshGate = RefreshGate()
    @ObservationIgnored private let hostRefreshGates = HostRefreshGates()

    convenience init() {
        self.init(
            defaults: .standard,
            visitsPersistence: VisitsPersistence(),
            gatherWindow: .milliseconds(75),
            gatherCompute: Luned.defaultGather)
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
        reaches = hosts.map { reaching($0) }
        gatherer = ModelGatherer(
            window: gatherWindow,
            compute: gatherCompute,
            isEqual: sameModel,
            current: { [weak self] in self?.model },
            apply: { [weak self] next in self?.applyModel(next) })
        applyModel(reaches.isEmpty ? nil : gatherCompute(makeGatherInput()))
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
        reaches.append(reaching(host))
        keep()
        if watching, let added = reaches.last { start(added) }
        gatherNow()
        return host
    }

    func remove(_ host: String) {
        guard let index = reaches.firstIndex(where: { $0.host == host }) else { return }
        if case .watching(let core, _) = reaches[index].wire {
            if let token = pushRegistration?.token {
                Task { _ = try? await core.unregisterPushDevice(token: token) }
            }
            core.stop()
        }
        let removed = reaches.remove(at: index)
        completeRefresh(removed.id)
        lastReached[host] = nil
        ids[host] = nil
        registeredPushTokens[host] = nil
        keep()
        gatherNow()
    }

    func setPushToken(
        _ token: String,
        environment: PushEnvironment,
        bundleId: String = Bundle.main.bundleIdentifier ?? "com.lorenzolfm.lune"
    ) {
        let trimmed = token.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        if pushRegistration?.token != trimmed || pushRegistration?.environment != environment {
            registeredPushTokens.removeAll()
        }
        pushRegistration = (token: trimmed, environment: environment, bundleId: bundleId)
        for reach in reaches {
            registerPushIfNeeded(for: reach)
        }
    }

    func order(_ hosts: [String]) {
        precondition(Set(hosts) == Set(self.hosts) && hosts.count == reaches.count)
        reaches = hosts.compactMap { host in reaches.first { $0.host == host } }
        keep()
        gatherNow()
    }

    func watch() {
        guard !watching else { return }
        watching = true
        watches += 1
        for index in reaches.indices {
            if case .refused = reaches[index].wire {
                restart(at: index)
            } else {
                start(reaches[index])
            }
        }
        gatherNow()
    }

    func reconnect(_ host: String) {
        guard watching, let index = reaches.firstIndex(where: { $0.host == host }),
            case .unreached = reaches[index].reached
        else { return }
        restart(at: index)
        gatherNow()
    }

    func refresh(via host: String) {
        _ = renewed(host)
    }

    func refreshHost(via host: String, timeout: Duration = Luned.refreshTimeout) async {
        guard !Task.isCancelled, let reach = renewed(host), case .watching = reach.wire
        else { return }
        await hostRefreshGates.wait(for: reach.id, timeout: timeout)
        await waitForGather()
    }

    private func renewed(_ host: String) -> Reach? {
        precondition(!host.isEmpty)
        guard watching, let index = reaches.firstIndex(where: { $0.host == host }) else {
            return nil
        }
        switch reaches[index].reached {
        case .unreached:
            restart(at: index)
            gatherNow()
        case .reaching:
            break
        case .reached:
            reissue(at: index)
        }
        return reaches[index]
    }

    private func restart(at index: Int) {
        precondition(watching)
        let old = reaches[index]
        if case .watching(let core, _) = old.wire { core.stop() }
        let next = reaching(old.host, last: old.telling)
        assert(next.id > old.id)
        assert(next.host == old.host)
        assert(next.telling === old.telling)
        reaches[index] = next
        completeRefresh(old.id)
        start(next)
    }

    private func reissue(at index: Int) {
        precondition(watching)
        precondition(reaches.indices.contains(index))
        let old = reaches[index]
        guard case .watching(let core, let heard) = old.wire else {
            assertionFailure("a reached host must hold a watching wire")
            return
        }
        made += 1
        let next = Reach(id: made, host: old.host, wire: .watching(core: core, heard: heard))
        assert(next.id > old.id)
        assert(next.host == old.host)
        assert(next.reached.isReached)
        reaches[index] = next
        completeRefresh(old.id)
        start(next)
    }

    func refresh() async {
        guard watching, !refreshGate.isPending, !Task.isCancelled else { return }
        let allReached = reaches.allSatisfy { $0.reached.isReached }
        if allReached { watches += 1 }
        var remaining: Set<UInt64> = []
        for index in reaches.indices {
            switch reaches[index].reached {
            case .unreached:
                restart(at: index)
            case .reaching:
                break
            case .reached:
                guard allReached else { continue }
                start(reaches[index])
            }
            if case .watching = reaches[index].wire {
                remaining.insert(reaches[index].id)
            }
        }
        if !allReached { gatherNow() }
        guard !remaining.isEmpty else { return }
        assert(remaining.count <= reaches.count)
        await refreshGate.wait(for: remaining, timeout: Luned.refreshTimeout)
    }

    func unwatch() {
        watching = false
        watches += 1
        finishRefreshes()
        for index in reaches.indices {
            guard case .watching(let core, let heard) = reaches[index].wire else { continue }
            core.stop()
            if case .told = heard { lastReached[reaches[index].host] = .now }
            reaches[index].wire = .watching(core: core, heard: heard.unwatched)
        }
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

    func route(toOptional machine: String?) throws -> (core: Core, far: String?) {
        guard let machine = machine ?? hosts.first else {
            throw Unanswered.Refused(why: Explained("no machine is named"))
        }
        return try route(to: machine)
    }

    func route(to machine: String) throws -> (core: Core, far: String?) {
        guard let route = model?.machines.first(where: { $0.name == machine })?.at else {
            throw Unanswered.Refused(why: Explained("the phone no longer shows \(machine)"))
        }
        guard let reach = reaches.first(where: { $0.host == route.via }) else {
            throw Unanswered.Refused(why: Explained("the phone no longer watches \(route.via)"))
        }
        switch reach.wire {
        case .refused(let why, _, _): throw Unanswered.Refused(why: why)
        case .watching(let core, _): return (core, route.on)
        }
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

    private func makeGatherInput() -> GatherInput {
        GatherInput(
            watched: reaches.map { $0.watched(known: ids[$0.host]) },
            visits: visits)
    }

    private func assignIfChanged<Value: Equatable>(
        _ target: ReferenceWritableKeyPath<Luned, Value>, _ next: Value
    ) {
        if self[keyPath: target] != next {
            self[keyPath: target] = next
        }
    }

    private func applyModel(_ next: Model?) {
        indexed = next.map(IndexedModel.init)
        assignIfChanged(\.hasModel, next != nil)
        assignIfChanged(
            \.waitingBadgeCount, (next?.needs.count ?? 0) + (next?.inbox.count { $0.waits } ?? 0))
        assignIfChanged(\.flowsBadgeCount, next?.flows.count { $0.flow.state.waits() } ?? 0)
        assignIfChanged(\.machineReaches, next?.machines.map(MachineReach.init) ?? [])
    }

    private func gatherNow() {
        if reaches.isEmpty {
            gatherer?.cancel()
            if indexed != nil { applyModel(nil) }
            return
        }
        gatherer?.runNow(makeGatherInput())
    }

    private func regather() {
        gatherer?.schedule { [weak self] in
            self?.makeGatherInput() ?? GatherInput(watched: [], visits: Visits.kept(visits: []))
        }
    }

    private func registerPushIfNeeded(for reach: Reach) {
        guard let registration = pushRegistration, reach.reached.isReached,
            registeredPushTokens[reach.host] != registration.token,
            case .watching(let core, _) = reach.wire
        else { return }
        let host = reach.host
        registeredPushTokens[host] = registration.token
        Task { [weak self] in
            do {
                try await core.registerPushDevice(
                    token: registration.token,
                    environment: registration.environment,
                    bundleId: registration.bundleId)
            } catch {
                guard let self else { return }
                if self.registeredPushTokens[host] == registration.token {
                    self.registeredPushTokens[host] = nil
                }
            }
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
        if let updated = reaches.first(where: { $0.id == reach }) {
            registerPushIfNeeded(for: updated)
        }
    }

    fileprivate func lost(_ why: Explained, of reach: UInt64, in watch: UInt64) {
        hear(reach, in: watch) { host, heard in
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
        guard watch == watches, let index = reaches.firstIndex(where: { $0.id == reach }),
            case .watching(let core, let heard) = reaches[index].wire
        else { return }
        reaches[index].wire = .watching(core: core, heard: hearing(reaches[index].host, heard))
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
