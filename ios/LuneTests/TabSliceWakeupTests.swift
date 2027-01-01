import Foundation
import LunePhone
import Observation
import Testing

@testable import Lune

private final class SliceObserverStore {
    var value: [Observer] = []
}

nonisolated private final class SliceFakeTelling: Telling, @unchecked Sendable {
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

private struct SliceWakeups {
    let inbox: LockedBox<Int>
    let tree: LockedBox<Int>
    let flows: LockedBox<Int>
    let usage: LockedBox<Int>

    func expect(inbox: Int, tree: Int, flows: Int, usage: Int) {
        #expect(self.inbox.withLock { $0 } == inbox)
        #expect(self.tree.withLock { $0 } == tree)
        #expect(self.flows.withLock { $0 } == flows)
        #expect(self.usage.withLock { $0 } == usage)
    }
}

@MainActor
struct TabSliceWakeupTests {
    private func withIsolatedDefaults(_ body: (UserDefaults) async throws -> Void) async throws {
        let suiteName = "lune-tests-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }
        try await body(defaults)
    }

    private func waitUntil(_ condition: () -> Bool) async {
        for _ in 0..<200 {
            if condition() { return }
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

    private func trackSliceWakeups(_ luned: Luned) -> SliceWakeups {
        SliceWakeups(
            inbox: trackWakeups { _ = luned.inboxSlice },
            tree: trackWakeups { _ = luned.treeSlice },
            flows: trackWakeups { _ = luned.flowsSlice },
            usage: trackWakeups { _ = luned.usageSlice })
    }

    private func makeWatchedLuned(
        defaults: UserDefaults,
        modelBox: LockedBox<Model>,
        observers: SliceObserverStore,
        gatherCount: LockedBox<Int>? = nil,
        gatherWindow: Duration = .milliseconds(10)
    ) async throws -> Luned {
        let luned = Luned(
            defaults: defaults,
            visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
            gatherWindow: gatherWindow,
            initialVisits: Visits.kept(visits: []),
            gatherCompute: { _ in
                gatherCount?.withLock { $0 += 1 }
                return modelBox.withLock { $0 }
            },
            startWatch: { _, observer in observers.value.append(observer) })
        try luned.add("mac")
        luned.watch()
        await waitUntil { observers.value.count == 1 }
        observers.value[0].changed(telling: SliceFakeTelling(id: 1))
        await waitUntil { luned.reaches.first?.reached == .reached }
        await luned.waitForGather()
        return luned
    }

    private func makeInitialSliceModel() -> Model {
        Model(
            machines: [
                emptyMachine("mac", reached: .reached),
                emptyMachine("linux", reached: .reached),
            ],
            inbox: [
                sampleAgent(machine: "mac", pid: 1, status: .busy, mark: .busy),
                sampleAgent(
                    machine: "linux", pid: 2,
                    status: .waiting(why: .input, message: "Reply"), mark: .waiting),
            ],
            flows: [sampleFlowEntry(state: .running, detail: "step 1")],
            needs: [sampleNeed()],
            subscriptions: [
                Subscription(
                    harness: .claudeCode,
                    windows: [UsageWindow(label: "5h", usedPermille: 200, resetsAt: nil)])
            ])
    }

    private func makeMultiHostBurstModel() -> Model {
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
                machine: agent.machine, pid: agent.pid, terminal: agent.terminal,
                name: agent.name, placed: placed,
                status: index.isMultiple(of: 2)
                    ? .busy : .waiting(why: .input, message: "Reply"),
                mark: index.isMultiple(of: 2) ? .busy : .waiting)
        }
        return Model(
            machines: fixture.model.machines,
            inbox: mixedInbox,
            flows: [sampleFlowEntry(machine: "host-0", state: .running, detail: "tick-0")],
            needs: [],
            subscriptions: [])
    }

    @Test func hearEmitsNoReachabilityWakeupsWhenStatusAndOrderAreUnchanged() async throws {
        try await withIsolatedDefaults { defaults in
            let observers = SliceObserverStore()
            let gatherCount = LockedBox<Int>(0)
            let luned = Luned(
                defaults: defaults,
                visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
                gatherWindow: .milliseconds(20),
                initialVisits: Visits.kept(visits: []),
                gatherCompute: { input in
                    gatherCount.withLock { $0 += 1 }
                    return Model(
                        machines: input.watched.map { emptyMachine($0.luned, reached: $0.reached) },
                        inbox: [], flows: [], needs: [], subscriptions: [])
                },
                startWatch: { _, observer in observers.value.append(observer) })

            try luned.add("mac")
            luned.watch()
            defer { luned.unwatch() }
            await waitUntil { observers.value.count == 1 }

            let reachWakes = trackWakeups { _ = luned.reaches }
            let directWakes = trackWakeups { _ = luned.directReach(via: "mac") }
            observers.value[0].changed(telling: SliceFakeTelling(id: 1))
            await waitUntil { luned.reaches.first?.reached == .reached }
            await luned.waitForGather()
            #expect(reachWakes.withLock { $0 } == 1)
            #expect(directWakes.withLock { $0 } == 1)

            let gathersBefore = gatherCount.withLock { $0 }
            let steadyReaches = trackWakeups { _ = luned.reaches }
            let steadyDirect = trackWakeups { _ = luned.directReach(via: "mac") }
            for _ in 0..<5 {
                observers.value[0].changed(telling: SliceFakeTelling(id: 1))
            }
            await waitUntil { gatherCount.withLock { $0 } > gathersBefore }
            await luned.waitForGather()
            #expect(steadyReaches.withLock { $0 } == 0)
            #expect(steadyDirect.withLock { $0 } == 0)

            let lostReaches = trackWakeups { _ = luned.reaches }
            observers.value[0].lost(why: Explained("offline"))
            await waitUntil { luned.reaches.first?.reached.isReached == false }
            #expect(lostReaches.withLock { $0 } == 1)
        }
    }

    @Test func hostMembershipAndOrderMutationsWakeReaches() async throws {
        try await withIsolatedDefaults { defaults in
            let luned = Luned(
                defaults: defaults,
                visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
                gatherWindow: .milliseconds(20),
                initialVisits: Visits.kept(visits: []),
                gatherCompute: { input in
                    Model(
                        machines: input.watched.map { emptyMachine($0.luned, reached: $0.reached) },
                        inbox: [], flows: [], needs: [], subscriptions: [])
                },
                startWatch: { _, _ in })

            let firstAdd = trackWakeups { _ = luned.reaches }
            try luned.add("mac")
            #expect(firstAdd.withLock { $0 } == 1)

            let secondAdd = trackWakeups { _ = luned.reaches }
            try luned.add("linux")
            #expect(secondAdd.withLock { $0 } == 1)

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

    @Test func flowAndSubscriptionUpdatesOnlyWakeMatchingTabSlices() async throws {
        try await withIsolatedDefaults { defaults in
            let modelBox = LockedBox<Model>(makeInitialSliceModel())
            let observers = SliceObserverStore()
            let luned = try await makeWatchedLuned(
                defaults: defaults, modelBox: modelBox, observers: observers)
            defer { luned.unwatch() }

            let flowWakes = trackSliceWakeups(luned)
            modelBox.withLock { current in
                current = Model(
                    machines: current.machines, inbox: current.inbox,
                    flows: [sampleFlowEntry(state: .waitingInteractive, detail: "step 2")],
                    needs: current.needs, subscriptions: current.subscriptions)
            }
            observers.value[0].changed(telling: SliceFakeTelling(id: 1))
            await waitUntil { luned.flowsSlice?.flows.first?.flow.detail == "step 2" }
            await luned.waitForGather()
            flowWakes.expect(inbox: 0, tree: 0, flows: 1, usage: 0)

            let usageWakes = trackSliceWakeups(luned)
            modelBox.withLock { current in
                current = Model(
                    machines: current.machines, inbox: current.inbox, flows: current.flows,
                    needs: current.needs,
                    subscriptions: [
                        Subscription(
                            harness: .claudeCode,
                            windows: [UsageWindow(label: "5h", usedPermille: 450, resetsAt: nil)])
                    ])
            }
            observers.value[0].changed(telling: SliceFakeTelling(id: 1))
            await waitUntil {
                luned.usageSlice?.subscriptions.first?.windows.first?.usedPermille == 450
            }
            await luned.waitForGather()
            usageWakes.expect(inbox: 0, tree: 0, flows: 0, usage: 1)

            luned.remove("mac")
            #expect(luned.model == nil && luned.indexed == nil && !luned.hasModel)
            #expect(luned.inboxSlice == nil && luned.treeSlice == nil)
            #expect(luned.flowsSlice == nil && luned.usageSlice == nil)
            #expect(luned.waitingBadgeCount == 0 && luned.flowsBadgeCount == 0)
            #expect(luned.machineReaches.isEmpty)
        }
    }
}

extension TabSliceWakeupTests {
    @Test func warningInboxAndMachineUpdatesWakeExactDependentSlices() async throws {
        try await withIsolatedDefaults { defaults in
            let modelBox = LockedBox<Model>(makeInitialSliceModel())
            let observers = SliceObserverStore()
            let luned = try await makeWatchedLuned(
                defaults: defaults, modelBox: modelBox, observers: observers)
            defer { luned.unwatch() }

            let warningWakes = trackSliceWakeups(luned)
            modelBox.withLock { current in
                current = Model(
                    machines: current.machines, inbox: current.inbox, flows: current.flows,
                    needs: current.needs, subscriptions: current.subscriptions,
                    launchWarnings: [LaunchWarning(machine: "mac", pid: 9, number: 1, text: "warn")]
                )
            }
            observers.value[0].changed(telling: SliceFakeTelling(id: 1))
            await waitUntil { luned.inboxSlice?.launchWarnings.count == 1 }
            await luned.waitForGather()
            warningWakes.expect(inbox: 1, tree: 0, flows: 0, usage: 0)

            let inboxWakes = trackSliceWakeups(luned)
            modelBox.withLock { current in
                current = Model(
                    machines: current.machines,
                    inbox: [sampleAgent(machine: "mac", pid: 99, status: .busy, mark: .busy)],
                    flows: current.flows, needs: current.needs,
                    subscriptions: current.subscriptions, launchWarnings: current.launchWarnings)
            }
            observers.value[0].changed(telling: SliceFakeTelling(id: 1))
            await waitUntil { luned.inboxSlice?.inbox.first?.pid == 99 }
            await luned.waitForGather()
            inboxWakes.expect(inbox: 1, tree: 0, flows: 0, usage: 1)

            let machineWakes = trackSliceWakeups(luned)
            modelBox.withLock { current in
                current = Model(
                    machines: [emptyMachine("mac", reached: .reached)],
                    inbox: current.inbox, flows: current.flows, needs: current.needs,
                    subscriptions: current.subscriptions, launchWarnings: current.launchWarnings)
            }
            observers.value[0].changed(telling: SliceFakeTelling(id: 1))
            await waitUntil { luned.treeSlice?.machines.count == 1 }
            await luned.waitForGather()
            machineWakes.expect(inbox: 1, tree: 1, flows: 1, usage: 1)
        }
    }

    @Test func multiHostFlowBurstCoalescesGathersAndEliminatesRedundantWakeups() async throws {
        try await withIsolatedDefaults { defaults in
            let modelBox = LockedBox<Model>(makeMultiHostBurstModel())
            let observers = SliceObserverStore()
            let gatherCount = LockedBox<Int>(0)
            let luned = Luned(
                defaults: defaults,
                visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
                gatherWindow: .milliseconds(20),
                initialVisits: Visits.kept(visits: []),
                gatherCompute: { _ in
                    gatherCount.withLock { $0 += 1 }
                    return modelBox.withLock { $0 }
                },
                startWatch: { _, observer in observers.value.append(observer) })

            try luned.add("host-0")
            try luned.add("host-1")
            luned.watch()
            defer { luned.unwatch() }
            await waitUntil { observers.value.count == 2 }
            observers.value[0].changed(telling: SliceFakeTelling(id: 1))
            observers.value[1].changed(telling: SliceFakeTelling(id: 2))
            await waitUntil {
                luned.directReach(via: "host-0") == .reached
                    && luned.directReach(via: "host-1") == .reached
            }
            await luned.waitForGather()

            let reachesWakes = trackWakeups { _ = luned.reaches }
            let directWakes = trackWakeups { _ = luned.directReach(via: "host-0") }
            let sliceWakes = trackSliceWakeups(luned)
            let gathersBefore = gatherCount.withLock { $0 }
            let tickCount = 20
            for tick in 1...tickCount {
                let flow = sampleFlowEntry(
                    machine: "host-0", state: .running, detail: "tick-\(tick)")
                modelBox.withLock { current in
                    current = Model(
                        machines: current.machines, inbox: current.inbox, flows: [flow],
                        needs: current.needs, subscriptions: current.subscriptions)
                }
                observers.value[0].changed(telling: SliceFakeTelling(id: 1))
            }
            await waitUntil { luned.flowsSlice?.flows.first?.flow.detail == "tick-\(tickCount)" }
            await luned.waitForGather()

            #expect(gatherCount.withLock { $0 } - gathersBefore < tickCount)
            #expect(reachesWakes.withLock { $0 } == 0)
            #expect(directWakes.withLock { $0 } == 0)
            sliceWakes.expect(inbox: 0, tree: 0, flows: 1, usage: 0)
            #expect(luned.inboxSlice?.layout.all.projectSections.count == 20)
        }
    }
}
