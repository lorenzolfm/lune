import Foundation
import LunePhone
import Observation

struct ProjectSeat: Hashable {
    let machine: String
    let project: UInt64
}

enum Heard {
    case nothing
    case told(Telling)
    case stale(Telling)
    case lost(Telling?, why: Explained, since: Date?)
}

enum Wire {
    case refused(why: Explained)
    case watching(core: Core, heard: Heard)
}

struct Reach: Identifiable {
    let id: UInt64
    let host: String
    var wire: Wire

    var reached: Reached {
        switch wire {
        case .refused(let why): .unreached(why: why, since: nil)
        case .watching(_, .lost(_, let why, let since)): .unreached(why: why, since: since)
        case .watching(_, .nothing): .reaching
        case .watching(_, .told), .watching(_, .stale): .reached
        }
    }

    fileprivate var telling: Telling? {
        switch wire {
        case .refused, .watching(_, .nothing): nil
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
        reaches = hosts.map(reaching)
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
        reaches.remove(at: index)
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
        watching = true
        watches += 1
        for index in reaches.indices {
            if case .refused = reaches[index].wire {
                reaches[index] = reaching(reaches[index].host)
            }
            start(reaches[index])
        }
        gather()
    }

    func reconnect(_ host: String) {
        guard let index = reaches.firstIndex(where: { $0.host == host }) else { return }
        if case .watching(let core, _) = reaches[index].wire { core.stop() }
        reaches[index] = reaching(host)
        if watching { start(reaches[index]) }
        gather()
    }

    func unwatch() {
        watching = false
        watches += 1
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

    private func projects(on machine: String) -> [Project] {
        guard case .kept(let projects)? = model?.machines.first(where: { $0.name == machine })?.held
        else { return [] }
        return projects
    }

    private func route(toOptional machine: String?) throws -> (core: Core, far: String?) {
        guard let machine = machine ?? hosts.first else {
            throw Unanswered.Refused(why: Explained("no machine is named"))
        }
        return try route(to: machine)
    }

    private func route(to machine: String) throws -> (core: Core, far: String?) {
        guard let route = model?.machines.first(where: { $0.name == machine })?.at else {
            throw Unanswered.Refused(why: Explained("the phone no longer shows \(machine)"))
        }
        guard let reach = reaches.first(where: { $0.host == route.via }) else {
            throw Unanswered.Refused(why: Explained("the phone no longer watches \(route.via)"))
        }
        switch reach.wire {
        case .refused(let why): throw Unanswered.Refused(why: why)
        case .watching(let core, _): return (core, route.on)
        }
    }

    private func reaching(_ host: String) -> Reach {
        made += 1
        do {
            return Reach(
                id: made, host: host, wire: .watching(core: try Core(host: host), heard: .nothing))
        } catch {
            return Reach(id: made, host: host, wire: .refused(why: Explained(error)))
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
            case .nothing:
                return .lost(nil, why: why, since: lastReached[host])
            case .stale(let telling):
                return .lost(telling, why: why, since: lastReached[host])
            case .told(let telling):
                lastReached[host] = .now
                keep()
                return .lost(telling, why: why, since: .now)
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
    }
}

extension Luned {
    func agent(at terminal: TerminalKey) -> Agent? {
        model?.inbox.first { $0.terminal == terminal && $0.seated }
    }

    func project(at seat: ProjectSeat) -> Project? {
        projects(on: seat.machine).first { $0.tag.id == seat.project }
    }

    func worktree(_ id: UInt64, on machine: String) -> Worktree? {
        projects(on: machine).lazy.flatMap(\.holds.worktrees).first { $0.id == id }
    }

    func converse(on machine: String?, in cwd: String?) throws -> Conversation {
        let (core, far) = try route(toOptional: machine)
        return core.converse(on: far, cwd: cwd)
    }

    func send(_ words: String, to chat: LunePhone.Chat, on machine: String) throws -> Asking {
        let (core, far) = try route(to: machine)
        return try chat.ask(core: core, on: far, words: words)
    }

    func talk(on machine: String?) throws -> Conversation {
        let (core, far) = try route(toOptional: machine)
        return core.talk(on: far)
    }

    func talkBrief(on machine: String?, request: BriefRequest) async throws -> TalkBrief {
        let (core, far) = try route(toOptional: machine)
        switch request {
        case .fetch: return try await core.talkBrief(on: far)
        case .retryFailed: return try await core.retryTalkBrief(on: far)
        }
    }

    func work(on machine: String, project: UInt64) async throws -> Listed {
        let (core, far) = try route(to: machine)
        return try await core.work(on: far, project: project)
    }

    func newAgent(
        on machine: String, project: UInt64, branch: String, harness: Harness, words: String
    )
        async throws -> Landed
    {
        let (core, far) = try route(to: machine)
        return try await core.newAgent(
            on: far, project: project, branch: branch, harness: harness, words: words)
    }

    func close(_ view: TerminalKey) async throws {
        let (core, far) = try route(to: view.machine())
        try await core.closeView(on: far, terminal: view)
    }

    func close(_ worktree: Worktree, on machine: String) async throws {
        let (core, far) = try route(to: machine)
        var seen = worktree.views.map(\.id)
        if let main = model?.machines.first(where: { $0.name == machine })?.mainOrchestrator,
            main.worktree == worktree.id
        {
            seen.append(main.view.id)
        }
        if let orchestrator = projects(on: machine)
            .compactMap(\.orchestrator)
            .first(where: { $0.worktree == worktree.id })
        {
            seen.append(orchestrator.view.id)
        }
        try await core.closeWorktree(on: far, worktree: worktree.id, seen: seen)
    }

    func startFlow(
        on machine: String, worktree: UInt64, interactive: Bool, prompt: String? = nil
    ) async throws -> Flow {
        let (core, far) = try route(to: machine)
        return try await core.startFlow(
            on: far, worktree: worktree, interactive: interactive, prompt: prompt)
    }

    func controlFlow(on machine: String, worktree: UInt64, control: FlowControl) async throws {
        let (core, far) = try route(to: machine)
        try await core.controlFlow(on: far, worktree: worktree, control: control)
    }

    func waiting(at terminal: TerminalKey) async throws -> Waiting {
        let (core, far) = try route(to: terminal.machine())
        return try await core.waiting(on: far, terminal: terminal)
    }

    func answer(_ answer: Answer, on screen: Screen) async throws {
        let (core, far) = try route(to: screen.terminal.machine())
        try await core.answer(on: far, screen: screen, answer: answer)
    }

    func terminal(_ terminal: TerminalKey) throws -> TerminalView {
        let (core, far) = try route(to: terminal.machine())
        return core.terminal(on: far, terminal: terminal)
    }

    func holdSize(_ terminal: TerminalKey, size: TerminalSize) throws -> SizeHold {
        let (core, far) = try route(to: terminal.machine())
        return core.holdSize(on: far, terminal: terminal, size: size)
    }
}

extension Heard {
    fileprivate var unwatched: Heard {
        switch self {
        case .nothing: .nothing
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
