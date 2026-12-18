import Foundation
import LunePhone
import Observation

struct ProjectSeat: Hashable {
    let machine: String
    let project: UInt64
}

enum Heard {
    case reaching(Telling?)
    case told(Telling)
    case stale(Telling)
    case lost(Telling?, why: Explained, since: Date?)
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

    fileprivate var telling: Telling? {
        switch wire {
        case .refused(_, let last, _), .watching(_, .reaching(let last)): last
        case .watching(_, .told(let telling)), .watching(_, .stale(let telling)): telling
        case .watching(_, .lost(let telling, _, _)): telling
        }
    }

    fileprivate func watched(known: UInt64?) -> Watched {
        Watched(luned: host, reached: reached, known: known, telling: telling)
    }
}

@Observable
final class Luned {
    private static let hostsKey = "hosts"
    private static let hostKey = "host"
    private static let reachedKey = "reached"
    private static let idsKey = "ids"
    private static let visitsKey = "visits"

    private(set) var reaches: [Reach] = []
    private(set) var model: Model?
    private var lastReached: [String: Date]
    private var ids: [String: UInt64]
    private var visits: Visits
    private var made: UInt64 = 0
    private var watches: UInt64 = 0
    private var watching = false
    private var regathers = false
    @ObservationIgnored private var refreshPending: Refresh?

    private struct Refresh {
        var remaining: Set<UInt64>
        let completion: CheckedContinuation<Void, Never>
    }

    init() {
        let kept = UserDefaults.standard
        let hosts = watchable(
            kept: kept.stringArray(forKey: Luned.hostsKey)
                ?? kept.string(forKey: Luned.hostKey).map { [$0] } ?? [])
        lastReached = (kept.dictionary(forKey: Luned.reachedKey) ?? [:]).compactMapValues {
            $0 as? Date
        }
        ids = (kept.dictionary(forKey: Luned.idsKey) ?? [:]).compactMapValues {
            ($0 as? NSNumber)?.uint64Value
        }
        visits = Visits.kept(
            visits: (kept.array(forKey: Luned.visitsKey) ?? []).compactMap(visit(kept:)))
        reaches = hosts.map { reaching($0) }
        gather()
    }

    var hosts: [String] { reaches.map(\.host) }

    func add(_ named: String) throws {
        let host = try admitted(named: named, watched: hosts)
        precondition(!hosts.contains(host))
        reaches.append(reaching(host))
        keep()
        if watching, let added = reaches.last { start(added) }
        gather()
    }

    func remove(_ host: String) {
        guard let index = reaches.firstIndex(where: { $0.host == host }) else { return }
        if case .watching(let core, _) = reaches[index].wire { core.stop() }
        let removed = reaches.remove(at: index)
        refreshed(removed.id)
        lastReached[host] = nil
        ids[host] = nil
        keep()
        gather()
    }

    func order(_ hosts: [String]) {
        precondition(Set(hosts) == Set(self.hosts) && hosts.count == reaches.count)
        reaches = hosts.compactMap { host in reaches.first { $0.host == host } }
        keep()
        gather()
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
        gather()
    }

    func reconnect(_ host: String) {
        guard watching, let index = reaches.firstIndex(where: { $0.host == host }),
            case .unreached = reaches[index].reached
        else { return }
        restart(at: index)
        gather()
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
        start(next)
    }

    func refresh() async {
        guard watching, refreshPending == nil, !Task.isCancelled else { return }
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
        if !allReached { gather() }
        guard !remaining.isEmpty else { return }
        assert(remaining.count <= reaches.count)
        await withCheckedContinuation { completion in
            precondition(refreshPending == nil)
            refreshPending = Refresh(remaining: remaining, completion: completion)
        }
    }

    private func refreshed(_ id: UInt64) {
        guard refreshPending?.remaining.remove(id) != nil,
            refreshPending?.remaining.isEmpty == true
        else { return }
        finishRefresh()
    }

    private func finishRefresh() {
        guard let pending = refreshPending else { return }
        if watching { precondition(pending.remaining.isEmpty) }
        refreshPending = nil
        pending.completion.resume()
    }

    func unwatch() {
        watching = false
        watches += 1
        finishRefresh()
        for index in reaches.indices {
            guard case .watching(let core, let heard) = reaches[index].wire else { continue }
            core.stop()
            if case .told = heard { lastReached[reaches[index].host] = .now }
            reaches[index].wire = .watching(core: core, heard: heard.unwatched)
        }
        keep()
        gather()
    }

    func saw(_ terminal: TerminalKey) {
        visits = visits.noted(terminal: terminal, at: .now)
        keep()
        gather()
    }

    func projects(on machine: String) -> [Project] {
        guard case .kept(let projects)? = model?.machines.first(where: { $0.name == machine })?.held
        else { return [] }
        return projects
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

    private func start(_ reach: Reach) {
        guard case .watching(let core, _) = reach.wire else { return }
        core.watch(observer: Watcher(luned: self, reach: reach.id, watch: watches))
    }

    private func keep() {
        UserDefaults.standard.set(hosts, forKey: Luned.hostsKey)
        UserDefaults.standard.set(lastReached, forKey: Luned.reachedKey)
        UserDefaults.standard.set(ids.mapValues { NSNumber(value: $0) }, forKey: Luned.idsKey)
        UserDefaults.standard.set(visits.listed().map(kept(visit:)), forKey: Luned.visitsKey)
    }

    private func gather() {
        model =
            reaches.isEmpty
            ? nil
            : gathered(
                watched: reaches.map { $0.watched(known: ids[$0.host]) }, visits: visits)
    }

    private func regather() {
        guard !regathers else { return }
        regathers = true
        Task { @MainActor in
            precondition(regathers)
            regathers = false
            gather()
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
        refreshed(reach)
    }
}

extension Heard {
    fileprivate var unwatched: Heard {
        switch self {
        case .reaching: self
        case .told(let telling), .stale(let telling): .stale(telling)
        case .lost: self
        }
    }
}

private func kept(visit: Visit) -> [String: Any] {
    ["machine": visit.machine, "terminal": visit.terminal, "at": visit.at]
}

private func visit(kept: Any) -> Visit? {
    guard let kept = kept as? [String: Any], let machine = kept["machine"] as? String,
        let terminal = kept["terminal"] as? String, let seen = kept["at"] as? Date
    else { return nil }
    return Visit(machine: machine, terminal: terminal, at: seen)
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
