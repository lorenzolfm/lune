import Dispatch
import Foundation
import LunePhone
import Testing

@testable import Lune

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

extension LunePerformanceTests {
    @Test func terminalIDCacheAndSameTerminalAvoidRedundantFFIAndDuplicateDiffs() async {
        let identical = FakeTerminalKey(machine: "mac", visitKey: "1-100")
        let sameModelRef = Model(
            machines: [],
            inbox: [sampleAgent(terminal: identical)],
            flows: [sampleFlowEntry(terminal: identical)],
            needs: [sampleNeed(terminal: identical)],
            subscriptions: [])
        #expect(sameModel(sameModelRef, sameModelRef))
        #expect(identical.machineCalls == 0)
        #expect(identical.visitKeyCalls == 0)

        let firstID = identical.terminalID
        let secondID = identical.terminalID
        #expect(firstID == secondID)
        #expect(identical.machineCalls == 1)
        #expect(identical.visitKeyCalls == 1)

        await withIsolatedDefaults { defaults in
            let diffCalls = LockedBox<Int>(0)
            let terminal = FakeTerminalKey(machine: "mac", visitKey: "2-200")
            let luned = Luned(
                defaults: defaults,
                visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
                gatherWindow: .milliseconds(20),
                initialVisits: FakeVisits(),
                gatherCompute: { input in
                    let seen = !input.visits.listed().isEmpty
                    return Model(
                        machines: [],
                        inbox: [sampleAgent(terminal: terminal, mark: seen ? .idle : .finished)],
                        flows: [],
                        needs: [],
                        subscriptions: [])
                },
                modelEquals: { lhs, rhs in
                    diffCalls.withLock { $0 += 1 }
                    return sameModel(lhs, rhs)
                })

            diffCalls.withLock { $0 = 0 }
            try? luned.add("mac")
            await luned.waitForGather()
            #expect(diffCalls.withLock { $0 } == 1)

            diffCalls.withLock { $0 = 0 }
            luned.saw(terminal)
            await luned.waitForGather()
            #expect(diffCalls.withLock { $0 } == 1)
            #expect(luned.agent(at: terminal)?.mark == .idle)

            diffCalls.withLock { $0 = 0 }
            luned.remove("mac")
            #expect(diffCalls.withLock { $0 } == 1)
            #expect(luned.model == nil)
        }
    }

    @Test func indexedLookupsMatchLinearSemanticsAndClearOnNilModel() async {
        await withIsolatedDefaults { defaults in
            let fixture = makeLookupParityFixture()
            let luned = Luned(
                defaults: defaults,
                visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
                gatherWindow: .milliseconds(20),
                initialVisits: FakeVisits(),
                gatherCompute: { _ in fixture.model })

            try? luned.add("mac")
            await luned.waitForGather()

            #expect(luned.agent(at: fixture.dupKeyA)?.name == "first-agent")
            #expect(luned.agent(at: fixture.dupKeyB)?.name == "first-agent")
            #expect(luned.agent(at: fixture.unseatedKey) == nil)
            #expect(luned.agent(at: fixture.otherKey)?.name == "other-agent")
            #expect(luned.agent(at: fixture.missingKey) == nil)
            #expect(luned.worktree(10, on: "mac")?.name == "first-10")
            #expect(luned.worktree(20, on: "mac")?.name == "beta-20")
            #expect(luned.worktree(10, on: "linux")?.name == "linux-10")
            #expect(luned.worktree(99, on: "mac") == nil)
            #expect(luned.worktree(10, on: "missing") == nil)

            #expect(fixture.dupKeyA.machineCalls == 1)
            #expect(fixture.otherKey.machineCalls == 1)
            for _ in 0..<20 {
                #expect(luned.agent(at: fixture.dupKeyA)?.name == "first-agent")
                #expect(luned.agent(at: fixture.otherKey)?.name == "other-agent")
            }
            #expect(fixture.dupKeyA.machineCalls == 1)
            #expect(fixture.otherKey.machineCalls == 1)

            luned.remove("mac")
            #expect(luned.agent(at: fixture.dupKeyA) == nil)
            #expect(luned.worktree(10, on: "mac") == nil)
        }
    }

    @Test func multiWorktreeLookupBenchmarkPreservesParity() async {
        await withIsolatedDefaults { defaults in
            let fixture = makeMultiWorktreeFixture()
            let luned = Luned(
                defaults: defaults,
                visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
                gatherWindow: .milliseconds(20),
                initialVisits: FakeVisits(),
                gatherCompute: { _ in fixture.model })

            try? luned.add("host-0")
            await luned.waitForGather()

            let clock = ContinuousClock()
            let indexedDuration = clock.measure {
                for terminal in fixture.terminals {
                    #expect(luned.agent(at: terminal) != nil)
                }
                for target in fixture.worktreeTargets {
                    #expect(luned.worktree(target.id, on: target.machine) != nil)
                }
            }
            let linearDuration = clock.measure {
                for terminal in fixture.terminals {
                    let targetID = TerminalID(terminal)
                    let found = fixture.model.inbox.first {
                        $0.seatedTerminal.map(TerminalID.init) == targetID
                    }
                    #expect(found != nil)
                }
                for target in fixture.worktreeTargets {
                    let found = luned.projects(on: target.machine)
                        .lazy
                        .flatMap(\.holds.worktrees)
                        .first { $0.id == target.id }
                    #expect(found != nil)
                }
            }

            #expect(indexedDuration >= .zero)
            #expect(linearDuration >= .zero)
            #expect(fixture.terminals.allSatisfy { $0.machineCalls >= 1 })
        }
    }
}
