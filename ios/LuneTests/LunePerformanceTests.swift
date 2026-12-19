import Dispatch
import Foundation
import LunePhone
import Testing

@testable import Lune

nonisolated private final class FakeTerminalKey: TerminalKey, @unchecked Sendable {
    private let hostName: String
    private let keyValue: String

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

    override func machine() -> String { hostName }
    override func visitKey() -> String { keyValue }
}

nonisolated private final class FakeVisits: Visits, @unchecked Sendable {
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

nonisolated private func sampleProjectTag(id: UInt64 = 1, name: String = "lune") -> ProjectTag {
    ProjectTag(id: id, name: name, colour: .blue)
}

nonisolated private func samplePlaced(projectID: UInt64 = 1, worktree: UInt64 = 10) -> Placed {
    Placed(project: sampleProjectTag(id: projectID), worktree: worktree, worktreeName: "main")
}

nonisolated private func sampleFlowEntry(
    machine: String = "mac",
    projectID: UInt64 = 1,
    worktree: UInt64 = 10,
    state: FlowState = .waitingInteractive,
    detail: String? = "step 1",
    since: Date? = Date(timeIntervalSince1970: 100),
    terminal: TerminalKey? = nil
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
            controls: [],
            interactive: false),
        terminal: terminal)
}

nonisolated private func sampleNeed(terminal: TerminalKey? = nil) -> Need {
    Need(
        id: 1,
        machine: "mac",
        project: "lune",
        what: "approve",
        action: "run",
        since: Date(timeIntervalSince1970: 100),
        terminal: terminal)
}

nonisolated private func sampleAgent(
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
    since: Date? = Date(timeIntervalSince1970: 100)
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
        seated: true)
}

@MainActor
struct LunePerformanceTests {
    @Test func modelGathererCoalescesRunsOffMainActorAndSkipsEqualModels() async {
        let offMainFlags = LockedBox<[Bool]>([])
        let computeCalls = LockedBox<Int>(0)
        var appliedModels: [Model?] = []
        var currentModel: Model?
        var latestCounter = 0

        let gatherer = ModelGatherer<Int, Model?>(
            window: .milliseconds(60),
            compute: { count in
                offMainFlags.withLock { $0.append(!Thread.isMainThread) }
                computeCalls.withLock { $0 += 1 }
                let agent = sampleAgent(
                    name: "agent-\(count > 0 ? 1 : 0)",
                    status: .waiting(why: .input, message: "msg"))
                return Model(
                    machines: [], inbox: [agent], flows: [], needs: [], subscriptions: [])
            },
            isEqual: sameModel,
            current: { currentModel },
            apply: { next in
                currentModel = next
                appliedModels.append(next)
            })

        for step in 1...5 {
            latestCounter = step
            gatherer.schedule { latestCounter }
        }
        await gatherer.waitForIdle()

        #expect(computeCalls.withLock { $0 } == 1)
        #expect(offMainFlags.withLock { $0 } == [true])
        #expect(appliedModels.count == 1)

        latestCounter = 6
        gatherer.schedule { latestCounter }
        await gatherer.waitForIdle()

        #expect(computeCalls.withLock { $0 } == 2)
        #expect(offMainFlags.withLock { $0 } == [true, true])
        #expect(appliedModels.count == 1)
    }

    @Test func modelGathererDropsStaleOutOfOrderResults() async {
        let slowStarted = DispatchSemaphore(value: 0)
        let releaseSlow = DispatchSemaphore(value: 0)
        var currentModel: Model?
        var appliedNames: [String] = []

        let gatherer = ModelGatherer<String, Model?>(
            window: .milliseconds(20),
            compute: { label in
                if label == "stale" {
                    slowStarted.signal()
                    releaseSlow.wait()
                }
                let agent = sampleAgent(name: label)
                return Model(
                    machines: [], inbox: [agent], flows: [], needs: [], subscriptions: [])
            },
            isEqual: sameModel,
            current: { currentModel },
            apply: { next in
                currentModel = next
                if let name = next?.inbox.first?.name {
                    appliedNames.append(name)
                }
            })

        gatherer.runNow("stale")
        await signalled(slowStarted)
        gatherer.runNow("fresh")
        await gatherer.waitForIdle()
        releaseSlow.signal()
        try? await Task.sleep(for: .milliseconds(50))

        #expect(currentModel?.inbox.first?.name == "fresh")
        #expect(appliedNames == ["fresh"])
    }

    @Test func inboxRowIdentitiesAndModelEqualityHandleVolatileMutations() {
        let terminalA = FakeTerminalKey(machine: "mac", visitKey: "7-12345")
        let agentA = sampleAgent(
            pid: 100,
            sessionCostMicroUsd: 1000,
            terminal: terminalA,
            status: .busy,
            mark: .busy,
            since: Date(timeIntervalSince1970: 100))
        let agentB = sampleAgent(
            pid: 100,
            sessionCostMicroUsd: 2500,
            terminal: terminalA,
            status: .waiting(why: .permission, message: "Allow?"),
            mark: .waiting,
            since: Date(timeIntervalSince1970: 300))
        let agentOther = sampleAgent(pid: 101, terminal: terminalA)
        #expect(agentA.identity == agentB.identity)
        #expect(agentA.identity != agentOther.identity)

        let needA = sampleNeed(terminal: terminalA)
        let flowA = sampleFlowEntry(detail: "initial", terminal: terminalA)
        let modelA = Model(
            machines: [], inbox: [agentA], flows: [flowA], needs: [needA], subscriptions: [])
        let costAgent = sampleAgent(
            pid: 100, sessionCostMicroUsd: 2000, terminal: terminalA, status: .busy,
            mark: .busy, since: Date(timeIntervalSince1970: 100))
        let modelCostChanged = Model(
            machines: [], inbox: [costAgent], flows: [flowA], needs: [needA], subscriptions: [])
        let modelNeedsChanged = Model(
            machines: [], inbox: [agentA], flows: [flowA], needs: [], subscriptions: [])
        #expect(sameModel(modelA, modelA))
        #expect(!sameModel(modelA, modelCostChanged))
        #expect(!sameModel(modelA, modelNeedsChanged))
    }

    private func withIsolatedDefaults(_ body: (UserDefaults) async -> Void) async {
        let suiteName = "lune-tests-\(UUID().uuidString)"
        guard let defaults = UserDefaults(suiteName: suiteName) else {
            Issue.record("failed to create isolated UserDefaults suite")
            return
        }
        defer { defaults.removePersistentDomain(forName: suiteName) }
        await body(defaults)
    }

    private func makeSawTestLuned(defaults: UserDefaults, terminal: TerminalKey) -> Luned {
        Luned(
            defaults: defaults,
            visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
            gatherWindow: .milliseconds(30),
            initialVisits: FakeVisits(),
            gatherCompute: { input in
                let seen = !input.visits.listed().isEmpty
                let agent = sampleAgent(
                    machine: "mac",
                    sessionCostMicroUsd: seen ? 500 : 100,
                    terminal: terminal,
                    status: .waiting(why: .permission, message: "Run?"),
                    mark: seen ? .idle : .finished,
                    since: Date(timeIntervalSince1970: 100))
                return Model(
                    machines: [],
                    inbox: [agent],
                    flows: [sampleFlowEntry(state: .waitingInteractive)],
                    needs: [sampleNeed(terminal: terminal)],
                    subscriptions: [])
            })
    }

    @Test func sawDoesNotChangeAgentScreenRequestOrTriggerDuplicateWaitingRPC() async {
        await withIsolatedDefaults { defaults in
            let terminal = FakeTerminalKey(machine: "mac", visitKey: "4-999")
            let luned = makeSawTestLuned(defaults: defaults, terminal: terminal)

            try? luned.add("mac")
            await luned.waitForGather()

            let beforeAgent = luned.agent(at: terminal)
            let beforeKey = beforeAgent.map(AgentScreenRequest.init)
            #expect(beforeAgent?.mark == .finished)
            #expect(luned.waitingBadgeCount == 2)
            #expect(luned.flowsBadgeCount == 1)
            #expect(luned.hasModel == true)

            var waitingRPCCount = 0
            var lastKey: AgentScreenRequest?
            func recordTaskRun(_ key: AgentScreenRequest?) {
                if lastKey != key {
                    lastKey = key
                    waitingRPCCount += 1
                }
            }
            recordTaskRun(beforeKey)
            luned.saw(terminal)
            await luned.waitForGather()

            let afterAgent = luned.agent(at: terminal)
            let afterKey = afterAgent.map(AgentScreenRequest.init)
            #expect(afterAgent?.mark == .idle)
            #expect(afterKey == beforeKey)
            recordTaskRun(afterKey)
            #expect(waitingRPCCount == 1)

            let busyKey = AgentScreenRequest(
                sampleAgent(machine: "mac", terminal: terminal, status: .busy))
            #expect(busyKey != afterKey)
            recordTaskRun(busyKey)
            #expect(waitingRPCCount == 2)
        }
    }

    @Test func sawDebouncesVisitsWritesAndUnwatchFlushesPendingWrites() async {
        await withIsolatedDefaults { defaults in
            let terminal = FakeTerminalKey(machine: "mac", visitKey: "4-999")
            let writeCount = LockedBox<Int>(0)
            let persistedKeys = LockedBox<[String]>([])
            let persistence = VisitsPersistence(
                delay: .milliseconds(400),
                write: { visits in
                    writeCount.withLock { $0 += 1 }
                    persistedKeys.withLock { $0 = visits.listed().map(\.terminal) }
                })
            let luned = Luned(
                defaults: defaults,
                visitsPersistence: persistence,
                gatherWindow: .milliseconds(30),
                initialVisits: FakeVisits(),
                gatherCompute: { _ in
                    Model(machines: [], inbox: [], flows: [], needs: [], subscriptions: [])
                })

            try? luned.add("mac")
            await luned.waitForGather()

            luned.saw(terminal)
            #expect(writeCount.withLock { $0 } == 0)
            #expect(defaults.array(forKey: VisitsPersistence.visitsKey) == nil)

            luned.unwatch()
            #expect(writeCount.withLock { $0 } == 1)
            #expect(persistedKeys.withLock { $0 } == ["4-999"])
        }
    }
}
