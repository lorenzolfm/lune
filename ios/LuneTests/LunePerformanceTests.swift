import Dispatch
import Foundation
import LunePhone
import Observation
import Testing

@testable import Lune

@MainActor
struct LunePerformanceTests {
    @Test func modelGathererCoalescesRunsOffMainActorAndSkipsEqualModels() async {
        let offMainFlags = LockedBox<[Bool]>([])
        let isEqualOffMainFlags = LockedBox<[Bool]>([])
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
            isEqual: { lhs, rhs in
                isEqualOffMainFlags.withLock { $0.append(!Thread.isMainThread) }
                return sameModel(lhs, rhs)
            },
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
        #expect(isEqualOffMainFlags.withLock { $0 } == [true])
        #expect(appliedModels.count == 1)

        latestCounter = 6
        gatherer.schedule { latestCounter }
        await gatherer.waitForIdle()

        #expect(computeCalls.withLock { $0 } == 2)
        #expect(offMainFlags.withLock { $0 } == [true, true])
        #expect(isEqualOffMainFlags.withLock { $0 } == [true, true])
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
        let terminalA = sampleTerminalKey(machine: "mac", id: 7, made: 12345)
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
        let flowA = sampleFlowEntry(
            detail: "initial", terminal: terminalA, terminalTitle: "Ship log")
        let flowRenamed = sampleFlowEntry(
            detail: "initial", terminal: terminalA, terminalTitle: "claude")
        let modelA = Model(
            machines: [], inbox: [agentA], flows: [flowA], needs: [needA], subscriptions: [])
        let costAgent = sampleAgent(
            pid: 100, sessionCostMicroUsd: 2000, terminal: terminalA, status: .busy,
            mark: .busy, since: Date(timeIntervalSince1970: 100))
        let modelCostChanged = Model(
            machines: [], inbox: [costAgent], flows: [flowA], needs: [needA], subscriptions: [])
        let modelFlowTitleChanged = Model(
            machines: [], inbox: [agentA], flows: [flowRenamed], needs: [needA], subscriptions: [])
        let modelNeedsChanged = Model(
            machines: [], inbox: [agentA], flows: [flowA], needs: [], subscriptions: [])
        #expect(sameModel(modelA, modelA))
        #expect(!sameModel(modelA, modelCostChanged))
        #expect(!sameModel(modelA, modelFlowTitleChanged))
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
            initialVisits: Visits.kept(visits: []),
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
            let terminal = sampleTerminalKey(machine: "mac", id: 4, made: 999)
            let luned = makeSawTestLuned(defaults: defaults, terminal: terminal)

            _ = try? luned.add("mac")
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
            let terminal = sampleTerminalKey(machine: "mac", id: 4, made: 999)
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
                initialVisits: Visits.kept(visits: []),
                gatherCompute: { _ in
                    Model(machines: [], inbox: [], flows: [], needs: [], subscriptions: [])
                })

            _ = try? luned.add("mac")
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
    private func gatheredLuned(_ model: Model, defaults: UserDefaults) async -> Luned {
        let luned = Luned(
            defaults: defaults,
            visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
            gatherWindow: .milliseconds(20),
            initialVisits: Visits.kept(visits: []),
            gatherCompute: { _ in model })
        _ = try? luned.add("mac")
        await luned.waitForGather()
        return luned
    }

    @Test func aTerminalIsReadOnceAndNotAtAllAgainstItself() {
        let terminal = CountingTerminalKey(machine: "mac", id: 1, made: 100)
        let view = sampleView(id: 1, found: .key(key: terminal))
        let orch = samplePinnedOrchestrator(view: view)
        let folderProject = sampleProject(
            id: 2, name: "folder", worktrees: [],
            folderWorktree: sampleWorktree(id: 20, name: "dir", views: [view]))
        let cloneProject = sampleProject(
            id: 1, name: "clone",
            worktrees: [sampleWorktree(id: 10, name: "wt", views: [view])],
            orchestrator: orch)
        let model = Model(
            machines: [
                sampleMachine(
                    name: "mac", projects: [cloneProject, folderProject], mainOrchestrator: orch)
            ],
            inbox: [sampleAgent(terminal: terminal)],
            flows: [sampleFlowEntry(terminal: terminal)],
            needs: [sampleNeed(terminal: terminal)],
            subscriptions: [])
        #expect(sameModel(model, model))
        #expect(terminal.machineCalls == 0)
        #expect(terminal.visitKeyCalls == 0)

        let named = TerminalID(sampleTerminalKey(machine: "mac", id: 1, made: 100))
        #expect(terminal.terminalID == named)
        #expect(terminal.terminalID == named)
        #expect(terminal.machineCalls == 1)
        #expect(terminal.visitKeyCalls == 1)
    }

    @Test func viewAndOrchestratorEqualityCachesReadsAndDetectsSingleFieldDiffs() {
        let first = makeMultiWorktreeFixture()
        let second = makeMultiWorktreeFixture()
        #expect(sameModel(first.model, first.model))
        let firstAll = first.terminals + first.orchestratorTerminals
        #expect(firstAll.allSatisfy { $0.machineCalls == 0 && $0.visitKeyCalls == 0 })

        #expect(sameModel(first.model, second.model))
        #expect(sameModel(first.model, second.model))
        let secondAll = second.terminals + second.orchestratorTerminals
        #expect(firstAll.allSatisfy { $0.machineCalls == 1 && $0.visitKeyCalls == 1 })
        #expect(secondAll.allSatisfy { $0.machineCalls == 1 && $0.visitKeyCalls == 1 })

        let fixtures = makeViewEqualityDiffFixtures()
        #expect(fixtures.unvariedFields == [])
        for variant in fixtures.variants {
            #expect(!sameModel(fixtures.base, variant))
        }
    }

    @Test func terminalsInDifferentObjectsCompareByWhatTheyName() {
        func model(made: UInt64?) -> Model {
            let terminal = made.map { sampleTerminalKey(machine: "mac", id: 1, made: $0) }
            return Model(
                machines: [], inbox: [sampleAgent(terminal: terminal)], flows: [], needs: [],
                subscriptions: [])
        }
        #expect(sameModel(model(made: 100), model(made: 100)))
        #expect(!sameModel(model(made: 100), model(made: 200)))
        #expect(!sameModel(model(made: 100), model(made: nil)))
        #expect(sameModel(model(made: nil), model(made: nil)))
    }

    @Test func lookupsFindTheFirstMatchAndNothingOnceTheModelIsGone() async {
        await withIsolatedDefaults { defaults in
            let fixture = makeLookupParityFixture()
            let luned = await gatheredLuned(fixture.model, defaults: defaults)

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

            #expect(
                luned.machineReaches == [
                    MachineReach(name: "mac", via: "mac", reached: .reached),
                    MachineReach(name: "linux", via: "linux", reached: .reached),
                ])

            luned.remove("mac")
            #expect(luned.model == nil)
            #expect(luned.hasModel == false)
            #expect(luned.machineReaches.isEmpty)
            #expect(luned.agent(at: fixture.dupKeyA) == nil)
            #expect(luned.worktree(10, on: "mac") == nil)
        }
    }

    @Test func lookupsAcrossManyWorktreesReadEachTerminalOnce() async {
        await withIsolatedDefaults { defaults in
            let fixture = makeMultiWorktreeFixture()
            let luned = await gatheredLuned(fixture.model, defaults: defaults)

            for _ in 0..<3 {
                for (terminal, target) in zip(fixture.terminals, fixture.worktreeTargets) {
                    #expect(luned.agent(at: terminal)?.name == "agent-\(target.id)")
                    #expect(luned.worktree(target.id, on: target.machine)?.id == target.id)
                }
            }
            #expect(fixture.terminals.count == 200)
            #expect(fixture.terminals.allSatisfy { $0.machineCalls == 1 })
            #expect(fixture.terminals.allSatisfy { $0.visitKeyCalls == 1 })
        }
    }

    @Test func aNewModelWakesWhoeverLookedUpAnAgent() async {
        await withIsolatedDefaults { defaults in
            let terminal = sampleTerminalKey(machine: "mac", id: 4, made: 999)
            let luned = makeSawTestLuned(defaults: defaults, terminal: terminal)
            _ = try? luned.add("mac")
            await luned.waitForGather()

            let wakes = LockedBox<Int>(0)
            withObservationTracking {
                #expect(luned.agent(at: terminal)?.mark == .finished)
            } onChange: {
                wakes.withLock { $0 += 1 }
            }
            luned.saw(terminal)
            await luned.waitForGather()
            #expect(wakes.withLock { $0 } == 1)
            #expect(luned.agent(at: terminal)?.mark == .idle)
        }
    }
}
