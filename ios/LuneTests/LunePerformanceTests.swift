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
            initialVisits: FakeVisits(),
            gatherCompute: { _ in model })
        _ = try? luned.add("mac")
        await luned.waitForGather()
        return luned
    }

    @Test func aTerminalIsReadOnceAndNotAtAllAgainstItself() {
        let terminal = FakeTerminalKey(machine: "mac", visitKey: "1-100")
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

        let named = TerminalID(FakeTerminalKey(machine: "mac", visitKey: "1-100"))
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
        func model(_ visitKey: String?) -> Model {
            let terminal = visitKey.map { FakeTerminalKey(machine: "mac", visitKey: $0) }
            return Model(
                machines: [], inbox: [sampleAgent(terminal: terminal)], flows: [], needs: [],
                subscriptions: [])
        }
        #expect(sameModel(model("1-100"), model("1-100")))
        #expect(!sameModel(model("1-100"), model("1-200")))
        #expect(!sameModel(model("1-100"), model(nil)))
        #expect(sameModel(model(nil), model(nil)))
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
            let terminal = FakeTerminalKey(machine: "mac", visitKey: "4-999")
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

private final class PerformanceObserverStore {
    var value: [Observer] = []
}

nonisolated private final class PerformanceFakeTelling: Telling, @unchecked Sendable {
    private let machineID: UInt64?

    init(id: UInt64? = nil) {
        self.machineID = id
        super.init(noHandle: .init())
    }

    required init(unsafeFromHandle handle: UInt64) {
        self.machineID = nil
        super.init(unsafeFromHandle: handle)
    }

    override func id() -> UInt64? { machineID }
}

extension LunePerformanceTests {
    private func waitUntil(_ condition: () -> Bool) async {
        for _ in 0..<200 where !condition() {
            try? await Task.sleep(for: .milliseconds(5))
        }
        #expect(condition())
    }

    private func trackWakeups(_ read: () -> Void) -> LockedBox<Int> {
        let wakes = LockedBox<Int>(0)
        withObservationTracking {
            read()
        } onChange: {
            wakes.withLock { $0 += 1 }
        }
        return wakes
    }

    @Test func hearEmitsNoReachabilityWakeupsWhenStatusAndOrderAreUnchanged() async {
        await withIsolatedDefaults { defaults in
            let observers = PerformanceObserverStore()
            let gatherCount = LockedBox<Int>(0)
            let luned = Luned(
                defaults: defaults,
                visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
                gatherWindow: .milliseconds(20),
                initialVisits: FakeVisits(),
                gatherCompute: { input in
                    gatherCount.withLock { $0 += 1 }
                    return Model(
                        machines: input.watched.map { emptyMachine($0.luned, reached: $0.reached) },
                        inbox: [], flows: [], needs: [], subscriptions: [])
                },
                startWatch: { _, observer in observers.value.append(observer) })

            let addWakes = trackWakeups { _ = luned.reaches }
            _ = try? luned.add("mac")
            #expect(addWakes.withLock { $0 } == 1)

            luned.watch()
            defer { luned.unwatch() }
            await waitUntil { observers.value.count == 1 }

            let reachTransitionWakes = trackWakeups { _ = luned.reaches }
            let directTransitionWakes = trackWakeups { _ = luned.directReach(via: "mac") }
            observers.value[0].changed(telling: PerformanceFakeTelling(id: 1))
            await waitUntil { luned.reaches.first?.reached == .reached }
            await luned.waitForGather()
            #expect(reachTransitionWakes.withLock { $0 } == 1)
            #expect(directTransitionWakes.withLock { $0 } == 1)

            let gathersBeforeSteady = gatherCount.withLock { $0 }
            let steadyReachesWakes = trackWakeups { _ = luned.reaches }
            let steadyDirectWakes = trackWakeups { _ = luned.directReach(via: "mac") }
            for _ in 0..<5 {
                observers.value[0].changed(telling: PerformanceFakeTelling(id: 1))
            }
            await waitUntil { gatherCount.withLock { $0 } > gathersBeforeSteady }
            await luned.waitForGather()
            #expect(steadyReachesWakes.withLock { $0 } == 0)
            #expect(steadyDirectWakes.withLock { $0 } == 0)

            let lostReachesWakes = trackWakeups { _ = luned.reaches }
            let lostDirectWakes = trackWakeups { _ = luned.directReach(via: "mac") }
            observers.value[0].lost(why: Explained("offline"))
            await waitUntil { luned.reaches.first?.reached.isReached == false }
            #expect(lostReachesWakes.withLock { $0 } == 1)
            #expect(lostDirectWakes.withLock { $0 } == 1)

            let secondAddWakes = trackWakeups { _ = luned.reaches }
            _ = try? luned.add("linux")
            #expect(secondAddWakes.withLock { $0 } == 1)

            let orderWakes = trackWakeups { _ = luned.reaches }
            luned.order(["linux", "mac"])
            #expect(orderWakes.withLock { $0 } == 1)
            #expect(luned.hosts == ["linux", "mac"])

            let removeWakes = trackWakeups { _ = luned.reaches }
            luned.remove("linux")
            #expect(removeWakes.withLock { $0 } == 1)
            #expect(luned.hosts == ["mac"])
        }
    }

    @Test func modelGathererBuildsIndexedModelAndInboxLayoutOffMainThreadAndSkipsUnchanged() async {
        let prepareOffMainFlags = LockedBox<[Bool]>([])
        let prepareCalls = LockedBox<Int>(0)
        var current = PreparedModel(indexed: nil, diff: .none)
        var appliedCount = 0

        let busyZeta = sampleAgent(
            machine: "host-0", pid: 1,
            placed: Placed(
                project: sampleProjectTag(id: 2, name: "zeta"), worktree: 20, worktreeName: "wt-z"),
            status: .busy, mark: .busy)
        let busyAlpha = sampleAgent(
            machine: "host-1", pid: 2,
            placed: Placed(
                project: sampleProjectTag(id: 1, name: "alpha"), worktree: 10, worktreeName: "wt-a"
            ),
            status: .busy, mark: .busy)
        let waitingAgent = sampleAgent(
            machine: "host-0", pid: 3,
            status: .waiting(why: .input, message: "Reply"), mark: .waiting)
        let offlineMachine = emptyMachine(
            "host-0", reached: .unreached(why: Explained("offline"), since: nil))
        let onlineMachine = emptyMachine("host-1", reached: .reached)
        let model = Model(
            machines: [offlineMachine, onlineMachine],
            inbox: [busyZeta, busyAlpha, waitingAgent],
            flows: [],
            needs: [sampleNeed()],
            subscriptions: [])

        let gatherer = ModelGatherer<Int, PreparedModel>(
            window: .milliseconds(20),
            compute: { _ in model },
            isEqual: sameModel,
            extract: { $0.indexed?.model },
            prepare: { previous, next in
                prepareOffMainFlags.withLock { $0.append(!Thread.isMainThread) }
                prepareCalls.withLock { $0 += 1 }
                return PreparedModel(
                    indexed: next.map(IndexedModel.init),
                    diff: ModelDiff.between(previous, next))
            },
            current: { current },
            apply: { next in
                current = next
                appliedCount += 1
            })

        gatherer.schedule { 1 }
        await gatherer.waitForIdle()
        #expect(prepareOffMainFlags.withLock { $0 } == [true])
        #expect(prepareCalls.withLock { $0 } == 1)
        #expect(appliedCount == 1)

        gatherer.schedule { 2 }
        await gatherer.waitForIdle()
        #expect(prepareCalls.withLock { $0 } == 1)
        #expect(appliedCount == 1)

        let layout = current.indexed?.inboxLayout
        let all = layout?.partition(only: nil)
        #expect(all?.waiting.count == 1)
        #expect(all?.projectSections.map { $0.key.project?.name ?? "" } == ["alpha", "zeta"])
        #expect(all?.hasStaleAgents == true)
        #expect(all?.hasStaleNeeds == false)

        let onlyHost0 = layout?.partition(only: "host-0")
        #expect(onlyHost0?.waiting.count == 1)
        #expect(onlyHost0?.projectSections.map { $0.key.project?.name ?? "" } == ["zeta"])
        #expect(onlyHost0?.away.count == 1)
        #expect(onlyHost0?.hasStaleAgents == true)

        let onlyHost1 = layout?.partition(only: "host-1")
        #expect(onlyHost1?.waiting.isEmpty == true)
        #expect(onlyHost1?.projectSections.map { $0.key.project?.name ?? "" } == ["alpha"])
        #expect(onlyHost1?.away.isEmpty == true)
        #expect(onlyHost1?.hasStaleAgents == false)
    }

    @Test func flowAndSubscriptionUpdatesOnlyWakeMatchingTabSlices() async {
        await withIsolatedDefaults { defaults in
            let machines = [
                emptyMachine("mac", reached: .reached),
                emptyMachine("linux", reached: .reached),
            ]
            let agents = [
                sampleAgent(machine: "mac", pid: 1, status: .busy, mark: .busy),
                sampleAgent(
                    machine: "linux", pid: 2,
                    status: .waiting(why: .input, message: "Reply"), mark: .waiting),
            ]
            let needs = [sampleNeed()]
            let initialFlow = sampleFlowEntry(detail: "step 1", state: .running)
            let initialSubscription = Subscription(
                harness: .claudeCode,
                windows: [UsageWindow(label: "5h", usedPermille: 200, resetsAt: nil)])
            let modelBox = LockedBox<Model>(
                Model(
                    machines: machines,
                    inbox: agents,
                    flows: [initialFlow],
                    needs: needs,
                    subscriptions: [initialSubscription]))

            let observers = PerformanceObserverStore()
            let luned = Luned(
                defaults: defaults,
                visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
                gatherWindow: .milliseconds(10),
                initialVisits: FakeVisits(),
                gatherCompute: { _ in modelBox.withLock { $0 } },
                startWatch: { _, observer in observers.value.append(observer) })

            _ = try? luned.add("mac")
            luned.watch()
            defer { luned.unwatch() }
            await waitUntil { observers.value.count == 1 }
            observers.value[0].changed(telling: PerformanceFakeTelling(id: 1))
            await waitUntil { luned.reaches.first?.reached == .reached }
            await luned.waitForGather()

            let flowInboxWakes = trackWakeups { _ = luned.inboxSlice }
            let flowTreeWakes = trackWakeups { _ = luned.treeSlice }
            let flowFlowsWakes = trackWakeups { _ = luned.flowsSlice }
            let flowUsageWakes = trackWakeups { _ = luned.usageSlice }

            modelBox.withLock { current in
                current = Model(
                    machines: current.machines,
                    inbox: current.inbox,
                    flows: [sampleFlowEntry(detail: "step 2", state: .waitingInteractive)],
                    needs: current.needs,
                    subscriptions: current.subscriptions)
            }
            observers.value[0].changed(telling: PerformanceFakeTelling(id: 1))
            await waitUntil { luned.flowsSlice?.flows.first?.flow.detail == "step 2" }
            await luned.waitForGather()

            #expect(flowFlowsWakes.withLock { $0 } == 1)
            #expect(flowInboxWakes.withLock { $0 } == 0)
            #expect(flowTreeWakes.withLock { $0 } == 0)
            #expect(flowUsageWakes.withLock { $0 } == 0)
            #expect(luned.flowsSlice?.flows.first?.flow.detail == "step 2")

            let usageInboxWakes = trackWakeups { _ = luned.inboxSlice }
            let usageTreeWakes = trackWakeups { _ = luned.treeSlice }
            let usageFlowsWakes = trackWakeups { _ = luned.flowsSlice }
            let usageUsageWakes = trackWakeups { _ = luned.usageSlice }

            modelBox.withLock { current in
                current = Model(
                    machines: current.machines,
                    inbox: current.inbox,
                    flows: current.flows,
                    needs: current.needs,
                    subscriptions: [
                        Subscription(
                            harness: .claudeCode,
                            windows: [UsageWindow(label: "5h", usedPermille: 450, resetsAt: nil)])
                    ])
            }
            observers.value[0].changed(telling: PerformanceFakeTelling(id: 1))
            await waitUntil {
                luned.usageSlice?.subscriptions.first?.windows.first?.usedPermille == 450
            }
            await luned.waitForGather()

            #expect(usageUsageWakes.withLock { $0 } == 1)
            #expect(usageInboxWakes.withLock { $0 } == 0)
            #expect(usageTreeWakes.withLock { $0 } == 0)
            #expect(usageFlowsWakes.withLock { $0 } == 0)
            #expect(
                luned.usageSlice?.subscriptions.first?.windows.first?.usedPermille == 450)

            luned.remove("mac")
            #expect(luned.model == nil)
            #expect(luned.indexed == nil)
            #expect(luned.inboxSlice == nil)
            #expect(luned.treeSlice == nil)
            #expect(luned.flowsSlice == nil)
            #expect(luned.usageSlice == nil)
            #expect(luned.hasModel == false)
            #expect(luned.waitingBadgeCount == 0)
            #expect(luned.flowsBadgeCount == 0)
            #expect(luned.machineReaches.isEmpty)
        }
    }

    @Test func multiHostBurstBenchmarkReducesMainActorWorkAndEliminatesRedundantWakeups() async {
        await withIsolatedDefaults { defaults in
            let fixture = makeMultiWorktreeFixture()
            let mixedInbox = fixture.model.inbox.enumerated().map { index, agent in
                let projectIndex = (index % 100) / 10
                let worktreeID = UInt64(index + 1)
                let placed = Placed(
                    project: sampleProjectTag(
                        id: UInt64(projectIndex + 1), name: "proj-\(projectIndex)"),
                    worktree: worktreeID,
                    worktreeName: "wt-\(worktreeID)")
                return sampleAgent(
                    machine: agent.machine,
                    pid: agent.pid,
                    terminal: agent.terminal,
                    name: agent.name,
                    placed: placed,
                    status: index.isMultiple(of: 2)
                        ? .busy : .waiting(why: .input, message: "Reply"),
                    mark: index.isMultiple(of: 2) ? .busy : .waiting)
            }
            let baseModel = Model(
                machines: fixture.model.machines,
                inbox: mixedInbox,
                flows: [sampleFlowEntry(machine: "host-0", detail: "tick-0", state: .running)],
                needs: [],
                subscriptions: [])

            let tickCount = 20
            let baselineStart = ContinuousClock.now
            var baselineSectionsCount = 0
            for tick in 1...tickCount {
                let tickModel = Model(
                    machines: baseModel.machines,
                    inbox: baseModel.inbox,
                    flows: [
                        sampleFlowEntry(
                            machine: "host-0", detail: "tick-\(tick)", state: .running)
                    ],
                    needs: baseModel.needs,
                    subscriptions: baseModel.subscriptions)
                let indexed = IndexedModel(tickModel)
                let others = indexed.model.inbox.filter { !$0.waits }
                let grouped = Dictionary(grouping: others, by: InboxProjectKey.init)
                let sorted = grouped.sorted { $0.key.precedes($1.key) }
                baselineSectionsCount = sorted.count
            }
            let baselineMainActorDuration = ContinuousClock.now - baselineStart
            #expect(baselineSectionsCount == 20)

            let modelBox = LockedBox<Model>(baseModel)
            let observers = PerformanceObserverStore()
            let luned = Luned(
                defaults: defaults,
                visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
                gatherWindow: .milliseconds(20),
                initialVisits: FakeVisits(),
                gatherCompute: { _ in modelBox.withLock { $0 } },
                startWatch: { _, observer in observers.value.append(observer) })

            _ = try? luned.add("host-0")
            _ = try? luned.add("host-1")
            luned.watch()
            defer { luned.unwatch() }
            await waitUntil { observers.value.count == 2 }
            observers.value[0].changed(telling: PerformanceFakeTelling(id: 1))
            observers.value[1].changed(telling: PerformanceFakeTelling(id: 2))
            await waitUntil {
                luned.directReach(via: "host-0") == .reached
                    && luned.directReach(via: "host-1") == .reached
            }
            await luned.waitForGather()

            let reachesWakes = trackWakeups { _ = luned.reaches }
            let directReachWakes = trackWakeups { _ = luned.directReach(via: "host-0") }
            let inboxWakes = trackWakeups { _ = luned.inboxSlice }
            let treeWakes = trackWakeups { _ = luned.treeSlice }
            let flowsWakes = trackWakeups { _ = luned.flowsSlice }
            let usageWakes = trackWakeups { _ = luned.usageSlice }

            let dispatchStart = ContinuousClock.now
            for tick in 1...tickCount {
                modelBox.withLock { current in
                    current = Model(
                        machines: current.machines,
                        inbox: current.inbox,
                        flows: [
                            sampleFlowEntry(
                                machine: "host-0", detail: "tick-\(tick)", state: .running)
                        ],
                        needs: current.needs,
                        subscriptions: current.subscriptions)
                }
                observers.value[0].changed(telling: PerformanceFakeTelling(id: 1))
            }
            let afterMainActorDispatchDuration = ContinuousClock.now - dispatchStart
            await waitUntil { luned.flowsSlice?.flows.first?.flow.detail == "tick-\(tickCount)" }
            await luned.waitForGather()

            #expect(reachesWakes.withLock { $0 } == 0)
            #expect(directReachWakes.withLock { $0 } == 0)
            #expect(inboxWakes.withLock { $0 } == 0)
            #expect(treeWakes.withLock { $0 } == 0)
            #expect(usageWakes.withLock { $0 } == 0)
            #expect(flowsWakes.withLock { $0 } >= 1)
            #expect(afterMainActorDispatchDuration < baselineMainActorDuration)
            #expect(luned.flowsSlice?.flows.first?.flow.detail == "tick-\(tickCount)")
            #expect(luned.inboxSlice?.layout.all.projectSections.count == 20)
        }
    }
}
