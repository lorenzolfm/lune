import Foundation
import LunePhone

@testable import Lune

nonisolated final class FakeTerminalKey: TerminalKey, @unchecked Sendable {
    private let hostName: String
    private let keyValue: String
    private let machineCallCount = LockedBox<Int>(0)
    private let visitKeyCallCount = LockedBox<Int>(0)

    var machineCalls: Int { machineCallCount.withLock { $0 } }
    var visitKeyCalls: Int { visitKeyCallCount.withLock { $0 } }

    init(machine: String, visitKey: String) {
        self.hostName = machine
        self.keyValue = visitKey
        super.init(noHandle: .init())
    }

    required init(unsafeFromHandle handle: UInt64) {
        self.hostName = ""
        self.keyValue = ""
        super.init(unsafeFromHandle: handle)
    }

    override func machine() -> String {
        machineCallCount.withLock { $0 += 1 }
        return hostName
    }

    override func visitKey() -> String {
        visitKeyCallCount.withLock { $0 += 1 }
        return keyValue
    }
}

nonisolated final class FakeVisits: Visits, @unchecked Sendable {
    private let items: [Visit]

    init(items: [Visit] = []) {
        self.items = items
        super.init(noHandle: .init())
    }

    required init(unsafeFromHandle handle: UInt64) {
        self.items = []
        super.init(unsafeFromHandle: handle)
    }

    override func listed() -> [Visit] { items }

    override func noted(terminal: TerminalKey, at seenAt: Date) -> Visits {
        var next = items.filter {
            $0.machine != terminal.machine() || $0.terminal != terminal.visitKey()
        }
        next.append(Visit(machine: terminal.machine(), terminal: terminal.visitKey(), at: seenAt))
        return FakeVisits(items: next)
    }
}

nonisolated final class LockedBox<Value>: @unchecked Sendable {
    private let lock = NSLock()
    private var value: Value

    init(_ value: Value) {
        self.value = value
    }

    func withLock<Result>(_ body: (inout Value) -> Result) -> Result {
        lock.lock()
        defer { lock.unlock() }
        return body(&value)
    }
}

nonisolated func sampleProjectTag(id: UInt64 = 1, name: String = "lune") -> ProjectTag {
    ProjectTag(id: id, name: name, colour: .blue)
}

nonisolated func samplePlaced(projectID: UInt64 = 1, worktree: UInt64 = 10) -> Placed {
    Placed(project: sampleProjectTag(id: projectID), worktree: worktree, worktreeName: "main")
}

nonisolated func sampleFlowEntry(
    machine: String = "mac",
    projectID: UInt64 = 1,
    worktree: UInt64 = 10,
    state: FlowState = .waitingInteractive,
    detail: String? = "step 1",
    since: Date? = Date(timeIntervalSince1970: 100),
    terminal: TerminalKey? = nil,
    terminalTitle: String = "feature"
) -> FlowEntry {
    FlowEntry(
        machine: machine,
        project: sampleProjectTag(id: projectID),
        worktree: worktree,
        worktreeName: "feature",
        flow: Flow(
            harness: .claudeCode,
            harnessNext: nil,
            flowName: "pr",
            progress: "1/3",
            activeView: nil,
            since: since,
            badge: "running",
            state: state,
            detail: detail,
            awaitingIdle: nil,
            limitResetsAt: nil,
            controls: [],
            interactive: false,
            overnight: false,
            pendingLandHold: nil,
            landHoldEditable: false),
        terminal: terminal.map { FlowTerminal(key: $0, title: terminalTitle) })
}

nonisolated func sampleNeed(terminal: TerminalKey? = nil) -> Need {
    Need(
        id: 1,
        machine: "mac",
        project: "lune",
        what: "approve",
        action: "run",
        since: Date(timeIntervalSince1970: 100),
        terminal: terminal)
}

nonisolated func sampleAgent(
    machine: String = "mac",
    pid: UInt32 = 42,
    startedAt: Date? = Date(timeIntervalSince1970: 50),
    harness: Harness? = .claudeCode,
    sessionCostMicroUsd: UInt64? = nil,
    terminal: TerminalKey? = nil,
    name: String = "claude",
    placed: Placed? = samplePlaced(),
    status: Status = .waiting(why: .permission, message: "Approve?"),
    mark: Mark = .waiting,
    since: Date? = Date(timeIntervalSince1970: 100),
    seated: Bool = true
) -> Agent {
    Agent(
        machine: machine,
        pid: pid,
        startedAt: startedAt,
        harness: harness,
        sessionCostMicroUsd: sessionCostMicroUsd,
        terminal: terminal,
        name: name,
        placed: placed,
        status: status,
        mark: mark,
        since: since,
        seated: seated)
}

nonisolated func sampleWorktree(id: UInt64, name: String) -> Worktree {
    Worktree(
        id: id,
        name: name,
        renamed: false,
        folder: "/tmp/\(name)",
        checkout: nil,
        seen: .working,
        views: [],
        flow: .none,
        tally: Tally(waiting: 0, dots: 0, busy: 0))
}

nonisolated func sampleProject(id: UInt64, name: String, worktrees: [Worktree]) -> Project {
    Project(
        tag: sampleProjectTag(id: id, name: name),
        dir: "/tmp/\(name)",
        missing: false,
        orchestrator: nil,
        holds: .clone(worktrees: worktrees, unopened: .listed(subfolders: [])),
        tally: Tally(waiting: 0, dots: 0, busy: 0))
}

nonisolated func sampleMachine(name: String, projects: [Project]) -> Machine {
    Machine(
        name: name,
        at: At(via: name, on: nil),
        reached: .reached,
        mainOrchestrator: nil,
        held: .kept(projects: projects),
        tally: Tally(waiting: 0, dots: 0, busy: 0))
}

nonisolated struct LookupParityFixture: Sendable {
    let model: Model
    let dupKeyA: FakeTerminalKey
    let dupKeyB: FakeTerminalKey
    let unseatedKey: FakeTerminalKey
    let otherKey: FakeTerminalKey
    let missingKey: FakeTerminalKey
}

nonisolated func makeLookupParityFixture() -> LookupParityFixture {
    let dupKeyA = FakeTerminalKey(machine: "mac", visitKey: "1-10")
    let dupKeyB = FakeTerminalKey(machine: "mac", visitKey: "1-10")
    let unseatedKey = FakeTerminalKey(machine: "mac", visitKey: "2-20")
    let otherKey = FakeTerminalKey(machine: "mac", visitKey: "3-30")
    let missingKey = FakeTerminalKey(machine: "mac", visitKey: "9-99")
    let model = Model(
        machines: [
            sampleMachine(
                name: "mac",
                projects: [
                    sampleProject(
                        id: 1, name: "alpha",
                        worktrees: [sampleWorktree(id: 10, name: "first-10")]),
                    sampleProject(
                        id: 2, name: "beta",
                        worktrees: [
                            sampleWorktree(id: 10, name: "second-10"),
                            sampleWorktree(id: 20, name: "beta-20"),
                        ]),
                ]),
            sampleMachine(
                name: "linux",
                projects: [
                    sampleProject(
                        id: 3, name: "gamma",
                        worktrees: [sampleWorktree(id: 10, name: "linux-10")])
                ]),
        ],
        inbox: [
            sampleAgent(pid: 1, terminal: dupKeyA, name: "first-agent"),
            sampleAgent(pid: 2, terminal: dupKeyB, name: "second-agent"),
            sampleAgent(pid: 3, terminal: unseatedKey, name: "unseated", seated: false),
            sampleAgent(pid: 4, terminal: otherKey, name: "other-agent"),
        ],
        flows: [],
        needs: [],
        subscriptions: [])
    return LookupParityFixture(
        model: model,
        dupKeyA: dupKeyA,
        dupKeyB: dupKeyB,
        unseatedKey: unseatedKey,
        otherKey: otherKey,
        missingKey: missingKey)
}

nonisolated struct MultiWorktreeFixture: Sendable {
    let model: Model
    let terminals: [FakeTerminalKey]
    let worktreeTargets: [(machine: String, id: UInt64)]
}

nonisolated func makeMultiWorktreeFixture(
    machineCount: Int = 2,
    projectsPerMachine: Int = 10,
    worktreesPerProject: Int = 10
) -> MultiWorktreeFixture {
    var machines: [Machine] = []
    var inbox: [Agent] = []
    var terminals: [FakeTerminalKey] = []
    var worktreeTargets: [(machine: String, id: UInt64)] = []
    var nextID: UInt64 = 1

    for machineIndex in 0..<machineCount {
        let machineName = "host-\(machineIndex)"
        var projects: [Project] = []
        for projectIndex in 0..<projectsPerMachine {
            var worktrees: [Worktree] = []
            for worktreeIndex in 0..<worktreesPerProject {
                let worktreeID = nextID
                nextID += 1
                let terminal = FakeTerminalKey(
                    machine: machineName, visitKey: "\(worktreeID)-1000")
                terminals.append(terminal)
                worktreeTargets.append((machineName, worktreeID))
                worktrees.append(
                    sampleWorktree(id: worktreeID, name: "wt-\(projectIndex)-\(worktreeIndex)"))
                inbox.append(
                    sampleAgent(
                        machine: machineName,
                        pid: UInt32(worktreeID),
                        terminal: terminal,
                        name: "agent-\(worktreeID)"))
            }
            projects.append(
                sampleProject(
                    id: UInt64(projectIndex + 1),
                    name: "proj-\(projectIndex)",
                    worktrees: worktrees))
        }
        machines.append(sampleMachine(name: machineName, projects: projects))
    }

    let model = Model(machines: machines, inbox: inbox, flows: [], needs: [], subscriptions: [])
    return MultiWorktreeFixture(
        model: model, terminals: terminals, worktreeTargets: worktreeTargets)
}
