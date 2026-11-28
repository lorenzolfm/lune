import Foundation
import LunePhone
import Observation

struct ProjectSeat: Hashable {
    let machine: At
    let project: UInt64
}

enum Heard {
    case nothing
    case model(Model)
    case stale(Model)
    case lost(Model?, why: String, since: Date?)
}

enum Wire {
    case refused(why: String)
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
        case .watching(_, .model), .watching(_, .stale): .reached
        }
    }

    fileprivate var watched: Watched {
        let told: Told =
            switch wire {
            case .refused(let why): .lost(model: nil, why: why, since: nil)
            case .watching(_, .nothing): .nothing
            case .watching(_, .model(let model)), .watching(_, .stale(let model)):
                .model(model: model)
            case .watching(_, .lost(let model, let why, let since)):
                .lost(model: model, why: why, since: since)
            }
        return Watched(host: host, told: told)
    }
}

@Observable
final class Luned {
    private static let hostsKey = "hosts"
    private static let hostKey = "host"
    private static let reachedKey = "reached"

    private(set) var reaches: [Reach] = []
    private(set) var model: Model?
    private var reached: [String: Date]
    private var made: UInt64 = 0
    private var watches: UInt64 = 0
    private var watching = false

    init() {
        let kept = UserDefaults.standard
        let hosts =
            kept.stringArray(forKey: Luned.hostsKey)
            ?? kept.string(forKey: Luned.hostKey).map { [$0] } ?? []
        reached = (kept.dictionary(forKey: Luned.reachedKey) ?? [:]).compactMapValues {
            $0 as? Date
        }
        reaches = hosts.map(reaching)
        gather()
    }

    var hosts: [String] { reaches.map(\.host) }

    func add(_ named: String) throws {
        let host = try tailnetName(named: named)
        guard !hosts.contains(host) else { return }
        reaches.append(reaching(host))
        keep()
        if watching, let added = reaches.last {
            start(added)
        }
        gather()
    }

    func remove(_ host: String) {
        guard let index = reaches.firstIndex(where: { $0.host == host }) else { return }
        if case .watching(let core, _) = reaches[index].wire {
            core.stop()
        }
        reaches.remove(at: index)
        reached[host] = nil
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

    func unwatch() {
        watching = false
        watches += 1
        for index in reaches.indices {
            guard case .watching(let core, let heard) = reaches[index].wire else { continue }
            core.stop()
            if case .model = heard {
                reached[reaches[index].host] = .now
            }
            reaches[index].wire = .watching(core: core, heard: heard.unwatched)
        }
        keep()
        gather()
    }

    func agent(at terminal: TerminalKey) -> Agent? {
        model?.inbox.first { $0.terminal == terminal }
    }

    func project(at seat: ProjectSeat) -> Project? {
        projects(at: seat.machine).first { $0.id == seat.project }
    }

    func worktree(_ id: UInt64, at machine: At) -> Worktree? {
        projects(at: machine).lazy.flatMap(\.holds.worktrees).first { $0.id == id }
    }

    func converse(at machine: At?, in cwd: String?) throws -> Conversation {
        guard let machine = machine ?? hosts.first.map({ At(via: $0, on: nil) }) else {
            throw Unanswered.Refused(why: "no machine is named")
        }
        return try core(machine.via).converse(on: machine.on, cwd: cwd)
    }

    func work(at machine: At, project: UInt64) async throws -> Listed {
        try await core(machine.via).work(on: machine.on, project: project)
    }

    func newAgent(at machine: At, project: UInt64, branch: String, words: String)
        async throws -> Landed
    {
        try await core(machine.via).newAgent(
            on: machine.on, project: project, branch: branch, words: words)
    }

    func close(_ view: TerminalKey) async throws {
        try await core(view.via()).closeView(terminal: view)
    }

    func close(_ worktree: Worktree, at machine: At) async throws {
        try await core(machine.via).closeWorktree(
            on: machine.on, worktree: worktree.id, seen: worktree.views.map(\.id),
            seenBrowsers: worktree.browsers)
    }

    func startFlow(
        at machine: At, worktree: UInt64, interactive: Bool, prompt: String? = nil
    ) async throws {
        try await core(machine.via).startFlow(
            on: machine.on, worktree: worktree, interactive: interactive, prompt: prompt)
    }

    func controlFlow(at machine: At, worktree: UInt64, control: FlowControl) async throws {
        try await core(machine.via).controlFlow(
            on: machine.on, worktree: worktree, control: control)
    }

    func waiting(at terminal: TerminalKey) async throws -> Waiting {
        try await core(terminal.via()).waiting(terminal: terminal)
    }

    func answer(_ answer: Answer, on screen: Screen) async throws {
        try await core(screen.terminal.via()).answer(screen: screen, answer: answer)
    }

    func terminal(_ terminal: TerminalKey, appearance: Appearance) throws -> TerminalView {
        try core(terminal.via()).terminal(terminal: terminal, appearance: appearance)
    }

    private func projects(at machine: At) -> [Project] {
        guard case .kept(let projects)? = model?.machines.first(where: { $0.at == machine })?.held
        else { return [] }
        return projects
    }

    private func core(_ via: String) throws -> Core {
        guard let reach = reaches.first(where: { $0.host == via }) else {
            throw Unanswered.Refused(why: "the phone no longer watches \(via)")
        }
        switch reach.wire {
        case .refused(let why): throw Unanswered.Refused(why: why)
        case .watching(let core, _): return core
        }
    }

    private func reaching(_ host: String) -> Reach {
        made += 1
        do {
            return Reach(
                id: made, host: host, wire: .watching(core: try Core(host: host), heard: .nothing))
        } catch {
            return Reach(id: made, host: host, wire: .refused(why: reason(error)))
        }
    }

    private func start(_ reach: Reach) {
        guard case .watching(let core, _) = reach.wire else { return }
        core.watch(observer: Watcher(luned: self, reach: reach.id, watch: watches))
    }

    private func keep() {
        UserDefaults.standard.set(hosts, forKey: Luned.hostsKey)
        UserDefaults.standard.set(reached, forKey: Luned.reachedKey)
    }

    private func gather() {
        model = reaches.isEmpty ? nil : gathered(watched: reaches.map(\.watched))
    }

    fileprivate func changed(_ model: Model, of reach: UInt64, in watch: UInt64) {
        hear(reach, in: watch) { _, _ in .model(model) }
    }

    fileprivate func lost(_ why: String, of reach: UInt64, in watch: UInt64) {
        hear(reach, in: watch) { host, heard in
            switch heard {
            case .nothing:
                return .lost(nil, why: why, since: reached[host])
            case .stale(let model):
                return .lost(model, why: why, since: reached[host])
            case .model(let model):
                reached[host] = .now
                keep()
                return .lost(model, why: why, since: .now)
            case .lost(let model, _, let since):
                return .lost(model, why: why, since: since)
            }
        }
    }

    private func hear(_ reach: UInt64, in watch: UInt64, _ hearing: (String, Heard) -> Heard) {
        precondition(watch <= watches)
        guard watch == watches, let index = reaches.firstIndex(where: { $0.id == reach }),
            case .watching(let core, let heard) = reaches[index].wire
        else { return }
        reaches[index].wire = .watching(core: core, heard: hearing(reaches[index].host, heard))
        gather()
    }
}

extension Heard {
    fileprivate var unwatched: Heard {
        switch self {
        case .nothing, .lost(nil, _, _): .nothing
        case .model(let model), .stale(let model), .lost(let model?, _, _): .stale(model)
        }
    }
}

func reason(_ error: Error) -> String {
    switch error {
    case Unanswered.Refused(let why), Unanswered.InDoubt(let why):
        why
    default:
        error.localizedDescription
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

    func changed(model: Model) {
        Task { @MainActor in luned.changed(model, of: reach, in: watch) }
    }

    func lost(why: String) {
        Task { @MainActor in luned.lost(why, of: reach, in: watch) }
    }
}
