import Foundation
import LunePhone
import Testing

@testable import Lune

@MainActor
struct ModelPreparationTests {
    private func makePartitionFixtureModel() -> Model {
        Model(
            machines: [
                emptyMachine("host-0", reached: .unreached(why: Explained("offline"), since: nil)),
                emptyMachine("host-1", reached: .reached),
            ],
            inbox: [
                sampleAgent(
                    machine: "host-0", pid: 1,
                    placed: Placed(
                        project: sampleProjectTag(id: 2, name: "zeta"), worktree: 20,
                        worktreeName: "wt-z"),
                    status: .busy, mark: .busy),
                sampleAgent(
                    machine: "host-1", pid: 2,
                    placed: Placed(
                        project: sampleProjectTag(id: 1, name: "alpha"), worktree: 10,
                        worktreeName: "wt-a"),
                    status: .busy, mark: .busy),
                sampleAgent(
                    machine: "host-0", pid: 3,
                    status: .waiting(why: .input, message: "Reply"), mark: .waiting),
            ],
            flows: [],
            needs: [sampleNeed()],
            subscriptions: [])
    }

    @Test func modelGathererPreparesIndexedModelOffMainThreadAndSkipsUnchanged() async {
        let prepareOffMain = LockedBox<[Bool]>([])
        let produceCalls = LockedBox<Int>(0)
        var current: IndexedModel?
        var appliedCount = 0
        let model = makePartitionFixtureModel()

        let gatherer = ModelGatherer<Int, PreparedModel>(
            window: .milliseconds(20),
            current: { current },
            produce: { _, previous in
                prepareOffMain.withLock { $0.append(!Thread.isMainThread) }
                produceCalls.withLock { $0 += 1 }
                return PreparedModel.prepare(previous: previous, next: model)
            },
            apply: { prepared in
                current = prepared.indexed
                appliedCount += 1
            })

        gatherer.schedule { 1 }
        await gatherer.waitForIdle()
        #expect(prepareOffMain.withLock { $0 } == [true])
        #expect(appliedCount == 1)

        gatherer.schedule { 2 }
        await gatherer.waitForIdle()
        #expect(produceCalls.withLock { $0 } == 2)
        #expect(appliedCount == 1)

        let layout = current?.inboxLayout
        #expect(layout?.partition(only: nil).waiting.count == 1)
        #expect(
            layout?.partition(only: nil).projectSections.map { $0.key.project?.name ?? "" } == [
                "alpha", "zeta",
            ])
        #expect(layout?.partition(only: nil).hasStaleAgents == true)
        #expect(layout?.partition(only: nil).hasStaleNeeds == false)
        #expect(layout?.partition(only: "host-0").away.count == 1)
        #expect(layout?.partition(only: "host-1").away.isEmpty == true)
        #expect(layout?.partition(only: "missing").projectSections.isEmpty == true)
    }

    @Test func preparedModelReusesIndicesAndInboxSliceSupportsNeedLookups() throws {
        let terminal = CountingTerminalKey(machine: "mac", id: 7, made: 700)
        let agent = sampleAgent(machine: "mac", terminal: terminal, status: .busy, mark: .busy)
        let base = Model(
            machines: [
                emptyMachine("mac", reached: .reached),
                emptyMachine("linux", reached: .unreached(why: Explained("offline"), since: nil)),
            ],
            inbox: [agent],
            flows: [sampleFlowEntry(state: .running, detail: "step 1")],
            needs: [sampleNeed(terminal: terminal)],
            subscriptions: [])

        let first = try #require(PreparedModel.prepare(previous: nil, next: base))
        #expect(first.diff == .all)
        #expect(PreparedModel.prepare(previous: first.indexed, next: base) == nil)

        let flowUpdated = Model(
            machines: base.machines,
            inbox: base.inbox,
            flows: [sampleFlowEntry(state: .waitingInteractive, detail: "step 2")],
            needs: base.needs,
            subscriptions: base.subscriptions)
        let second = try #require(PreparedModel.prepare(previous: first.indexed, next: flowUpdated))
        #expect(second.diff.flowsChanged)
        #expect(!second.diff.affectsInboxSlice)
        #expect(second.indexed?.flowsBadgeCount == 1)

        let slice = try #require(first.indexed.map(InboxSlice.init))
        let copy = slice
        let callsBefore = terminal.machineCalls + terminal.visitKeyCalls
        #expect(slice == copy)
        #expect(terminal.machineCalls + terminal.visitKeyCalls == callsBefore)

        #expect(slice.hasSeatedAgent(at: terminal))
        #expect(slice.isMachineReached("mac"))
        #expect(!slice.isMachineReached("linux"))
        let dest = InboxTerminalDestination.forNeed(
            sampleNeed(terminal: terminal),
            title: "lune · Orchestrator",
            hasSeatedAgent: slice.hasSeatedAgent(at: terminal))
        #expect(dest == .session(terminal))
    }
}
