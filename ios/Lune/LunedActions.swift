import Foundation
import LunePhone

extension Luned {
    convenience init() {
        self.init(defaults: .standard, visitsPersistence: VisitsPersistence())
    }

    nonisolated static func defaultGather(_ input: GatherInput) -> Model? {
        input.watched.isEmpty ? nil : gathered(watched: input.watched, visits: input.visits)
    }

    var model: Model? { indexed?.model }

    var hosts: [String] { reaches.map(\.host) }

    func directReach(via host: String) -> Reached? {
        reaches.first { $0.host == host }?.reached
    }

    func assertModelInvariants() {
        assert(hasModel == (indexed != nil))
        assert((inboxSlice != nil) == hasModel)
        assert((treeSlice != nil) == hasModel)
        assert((flowsSlice != nil) == hasModel)
        assert((usageSlice != nil) == hasModel)
        assert(waitingBadgeCount == (indexed?.waitingBadgeCount ?? 0))
        assert(flowsBadgeCount == (indexed?.flowsBadgeCount ?? 0))
        assert(machineReaches == (indexed?.model.machines.map(MachineReach.init) ?? []))
        if let next = indexed {
            assert(inboxSlice == InboxSlice(next))
            assert(treeSlice == TreeSlice(next.model))
            assert(flowsSlice == FlowsSlice(next.model))
            assert(usageSlice == UsageSlice(next.model))
        }
    }

    func agent(at terminal: TerminalKey) -> Agent? {
        indexed?.agent(at: terminal)
    }

    func projects(on machine: String) -> [Project] {
        guard case .kept(let projects)? = model?.machines.first(where: { $0.name == machine })?.held
        else { return [] }
        return projects
    }

    func project(at seat: ProjectSeat) -> Project? {
        projects(on: seat.machine).first { $0.tag.id == seat.project }
    }

    func worktree(_ id: UInt64, on machine: String) -> Worktree? {
        indexed?.worktree(id, on: machine)
    }

    func isMachineReached(_ machine: String) -> Bool {
        indexed?.reached(machine)?.isReached ?? false
    }

    func blockedReason(on machine: String) -> String? {
        MachineReachability.blockedReason(machine: machine, reached: indexed?.reached(machine))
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

    func overnightQueue(on machine: String) async throws -> OvernightQueue? {
        let (core, far) = try route(to: machine)
        return try await core.listOvernightQueue(on: far)
    }

    func changeOvernightQueue(
        on machine: String, _ change: OvernightChange
    ) async throws -> OvernightQueue {
        let (core, far) = try route(to: machine)
        switch change {
        case .remove(let issueUrl):
            return try await core.removeOvernightQueue(on: far, issueUrls: [issueUrl])
        case .clearNeedingYou:
            return try await core.pruneOvernightQueue(on: far)
        }
    }

    func work(on machine: String, project: UInt64) async throws -> Listed {
        let (core, far) = try route(to: machine)
        return try await core.work(on: far, project: project)
    }

    func newAgent(
        on machine: String, project: UInt64, branch: String, harness: Harness, words: String,
        launchOptions: LaunchOptions? = nil
    )
        async throws -> Landed
    {
        let (core, far) = try route(to: machine)
        return try await core.newAgent(
            on: far, project: project, branch: branch, harness: harness, words: words,
            launchOptions: launchOptions)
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
        on machine: String, worktree: UInt64, interactive: Bool, prompt: String? = nil,
        landHold: LandHold = .unheld
    ) async throws -> Flow {
        let (core, far) = try route(to: machine)
        return try await core.startFlow(
            on: far, worktree: worktree, interactive: interactive, prompt: prompt,
            landHold: landHold)
    }

    func setFlowHold(
        on machine: String, worktree: UInt64, landHold: LandHold
    ) async throws -> Flow {
        let (core, far) = try route(to: machine)
        return try await core.setFlowHold(on: far, worktree: worktree, landHold: landHold)
    }

    func moveFlow(
        on machine: String, worktree: UInt64, target: MoveFlowTarget
    ) async throws -> Flow {
        let (core, far) = try route(to: machine)
        return try await core.moveFlow(on: far, worktree: worktree, target: target)
    }

    func clearStartAfter(
        on machine: String, worktree: UInt64
    ) async throws -> Flow {
        let (core, far) = try route(to: machine)
        return try await core.clearStartAfter(on: far, worktree: worktree)
    }

    func controlFlow(
        on machine: String, worktree: UInt64, control: FlowControl, harness: Harness? = nil
    ) async throws {
        let (core, far) = try route(to: machine)
        try await core.controlFlow(
            on: far, worktree: worktree, control: control, harness: harness)
    }

    func needDone(_ need: Need) async throws {
        guard let model, model.needs.contains(need) else {
            throw Unanswered.Refused(
                why: Explained("Need \(need.id) on \(need.machine) has changed or closed."))
        }
        let (core, far) = try route(to: need.machine)
        try await core.needDone(on: far, id: need.id)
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

    func watchedHost(for terminal: TerminalKey) -> String? {
        let name = terminal.machine()
        guard let via = machineReaches.first(where: { $0.name == name })?.via,
            directReach(via: via) != nil
        else { return nil }
        return via
    }

    func refreshForRetry(of terminal: TerminalKey) async {
        if let host = watchedHost(for: terminal) {
            if await refreshHost(via: host) == .settled { return }
        } else {
            await refresh()
        }
        guard !Task.isCancelled else { return }
        await waitForGather()
    }

    func reachedRoute(to terminal: TerminalKey) -> At? {
        let name = terminal.machine()
        guard let machine = model?.machines.first(where: { $0.name == name }),
            machine.reached.isReached
        else { return nil }
        return machine.at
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
        guard let reach = wires.first(where: { $0.host == route.via }) else {
            throw Unanswered.Refused(why: Explained("the phone no longer watches \(route.via)"))
        }
        switch reach.wire {
        case .refused(let why, _, _): throw Unanswered.Refused(why: why)
        case .watching(let core, _): return (core, route.on)
        }
    }
}
