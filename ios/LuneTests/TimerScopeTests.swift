import Foundation
import LunePhone
import Testing

@testable import Lune

@MainActor
struct TimerScopeTests {
    private let baseDate = Date(timeIntervalSince1970: 1_700_000_000)

    private var offline: Reached {
        .unreached(why: Explained("offline"), since: nil)
    }

    private func overnightEntry(machine: String) -> OvernightQueueEntry {
        OvernightQueueEntry(
            machine: machine,
            queue: OvernightQueue(
                orders: [],
                admission: .stopped(why: "paused"),
                notices: []
            )
        )
    }

    @Test func flowsNextDeadlineHandlesNilNonDoneExpiredAndMultiEntryOrdering() {
        let now = baseDate
        let running = sampleFlowEntry(
            worktree: 1, state: .running, since: now.addingTimeInterval(-3_600))
        let doneWithoutSince = sampleFlowEntry(worktree: 2, state: .merged, since: nil)
        let expiredDone = sampleFlowEntry(
            worktree: 3, state: .reviewed, since: now.addingTimeInterval(-86_401))
        let laterDone = sampleFlowEntry(
            worktree: 4, state: .readyToMerge, since: now.addingTimeInterval(-1_800))
        let earlierDone = sampleFlowEntry(
            worktree: 5, state: .merged, since: now.addingTimeInterval(-7_200))

        #expect(FlowsSchedule.nextDeadline(for: [], after: now) == nil)
        #expect(
            FlowsSchedule.nextDeadline(
                for: [running, doneWithoutSince, expiredDone], after: now) == nil)

        let expectedEarliest = now.addingTimeInterval(-7_200 + 86_400)
        let deadline = FlowsSchedule.nextDeadline(
            for: [running, doneWithoutSince, expiredDone, laterDone, earlierDone],
            after: now
        )
        #expect(deadline == expectedEarliest)
    }

    @Test func flowsVisibilityHidesDoneFlowsAfter24HoursAndKeepsActiveFlows() {
        let now = baseDate
        let oldRunning = sampleFlowEntry(
            worktree: 1, state: .running, since: now.addingTimeInterval(-200_000))
        let doneNoSince = sampleFlowEntry(worktree: 2, state: .merged, since: nil)
        let doneAtBoundary = sampleFlowEntry(
            worktree: 3, state: .merged, since: now.addingTimeInterval(-86_400))
        let donePastBoundary = sampleFlowEntry(
            worktree: 4, state: .reviewed, since: now.addingTimeInterval(-86_400.001))
        let doneRecent = sampleFlowEntry(
            worktree: 5, state: .readyToMerge, since: now.addingTimeInterval(-3_600))

        let all = [oldRunning, doneNoSince, doneAtBoundary, donePastBoundary, doneRecent]
        let visible = FlowsSchedule.visibleFlows(all, at: now)
        #expect(visible.map(\.worktree) == [1, 2, 3, 5])
        #expect(FlowsSchedule.nextDeadline(for: [doneAtBoundary], after: now) == now)

        let afterBoundary = now.addingTimeInterval(0.001)
        #expect(FlowsSchedule.visibleFlows([doneAtBoundary], at: afterBoundary).isEmpty)
        #expect(FlowsSchedule.nextDeadline(for: [doneAtBoundary], after: afterBoundary) == nil)
    }

    @Test func usageNextDeadlineHandlesNilExpiredBoundaryAndMultiSubscriptionOrdering() {
        let now = baseDate
        let past = now.addingTimeInterval(-10)
        let soon = now.addingTimeInterval(300)
        let later = now.addingTimeInterval(1_800)

        let empty = [Subscription(harness: .claudeCode, windows: [])]
        #expect(UsageSchedule.nextDeadline(for: [], after: now) == nil)
        #expect(UsageSchedule.nextDeadline(for: empty, after: now) == nil)

        let nonFuture = [
            Subscription(
                harness: .claudeCode,
                windows: [
                    UsageWindow(label: "no-reset", usedPermille: 100, resetsAt: nil),
                    UsageWindow(label: "past", usedPermille: 200, resetsAt: past),
                    UsageWindow(label: "exact", usedPermille: 300, resetsAt: now),
                ])
        ]
        #expect(UsageSchedule.nextDeadline(for: nonFuture, after: now) == nil)

        let mixed = [
            Subscription(
                harness: .claudeCode,
                windows: [
                    UsageWindow(label: "later", usedPermille: 100, resetsAt: later),
                    UsageWindow(label: "past", usedPermille: 200, resetsAt: past),
                ]),
            Subscription(
                harness: .codex,
                windows: [
                    UsageWindow(label: "soon", usedPermille: 300, resetsAt: soon),
                    UsageWindow(label: "no-reset", usedPermille: 400, resetsAt: nil),
                ]),
        ]
        #expect(UsageSchedule.nextDeadline(for: mixed, after: now) == soon)
    }

    @Test func usageActiveSubscriptionsDropsWindowsAtResetsAtAndDropsEmptySubscriptions() {
        let now = baseDate
        let expiredAt = now.addingTimeInterval(600)
        let subs = [
            Subscription(
                harness: .claudeCode,
                windows: [
                    UsageWindow(label: "5h", usedPermille: 400, resetsAt: expiredAt),
                    UsageWindow(label: "open", usedPermille: 100, resetsAt: nil),
                ]),
            Subscription(
                harness: .codex,
                windows: [
                    UsageWindow(label: "daily", usedPermille: 900, resetsAt: expiredAt)
                ]),
        ]

        let before = UsageSchedule.activeSubscriptions(subs, at: now)
        #expect(before.count == 2)
        #expect(before[0].windows.map(\.label) == ["5h", "open"])
        #expect(before[1].windows.map(\.label) == ["daily"])

        let atReset = UsageSchedule.activeSubscriptions(subs, at: expiredAt)
        #expect(atReset.count == 1)
        #expect(atReset[0].harness == .claudeCode)
        #expect(atReset[0].windows.map(\.label) == ["open"])
        #expect(UsageSchedule.nextDeadline(for: subs, after: expiredAt) == nil)
    }

    private struct FlowStaleCase {
        let flows: [FlowEntry]
        let overnight: [OvernightQueueEntry]
        let away: [Machine]
    }

    @Test func staleMachinePredicatesMatchLinearScanBehavior() {
        let online = emptyMachine("mac", reached: .reached)
        let awayOne = emptyMachine("linux", reached: offline)
        let awayTwo = emptyMachine("box", reached: .reaching)
        let away = [awayOne, awayTwo]

        let onlineFlow = sampleFlowEntry(machine: "mac", worktree: 1)
        let offlineFlow = sampleFlowEntry(machine: "box", worktree: 2)
        let onlineOvernight = overnightEntry(machine: "mac")
        let offlineOvernight = overnightEntry(machine: "linux")
        let onlineAgent = sampleAgent(machine: "mac", pid: 1)
        let offlineAgent = sampleAgent(machine: "linux", pid: 2)

        let flowCases = [
            FlowStaleCase(flows: [], overnight: [], away: []),
            FlowStaleCase(
                flows: [onlineFlow], overnight: [onlineOvernight],
                away: [online].filter { !$0.reached.isReached }),
            FlowStaleCase(flows: [onlineFlow], overnight: [onlineOvernight], away: away),
            FlowStaleCase(
                flows: [onlineFlow, offlineFlow], overnight: [onlineOvernight], away: away),
            FlowStaleCase(
                flows: [onlineFlow], overnight: [onlineOvernight, offlineOvernight], away: away),
            FlowStaleCase(flows: [offlineFlow], overnight: [offlineOvernight], away: away),
        ]
        for item in flowCases {
            let expectedFlows = item.flows.contains { entry in
                item.away.contains { $0.name == entry.machine }
            }
            let expectedOvernight = item.overnight.contains { entry in
                item.away.contains { $0.name == entry.machine }
            }
            let actual = FlowsSchedule.staleStatus(
                visibleFlows: item.flows,
                overnightEntries: item.overnight,
                awayMachines: item.away
            )
            #expect(actual == FlowsStaleStatus(flows: expectedFlows, overnight: expectedOvernight))
        }

        let costCases: [([Agent], [Machine])] = [
            ([], []),
            ([onlineAgent], away),
            ([onlineAgent, offlineAgent], away),
            ([offlineAgent], []),
        ]
        for (inbox, awayMachines) in costCases {
            let expected = inbox.contains { agent in
                awayMachines.contains { $0.name == agent.machine }
            }
            #expect(
                UsageSchedule.hasStaleCosts(inbox: inbox, awayMachines: awayMachines) == expected)
        }
    }
}

extension TimerScopeTests {
    private struct BenchmarkFixture {
        let flows: [FlowEntry]
        let overnight: [OvernightQueueEntry]
        let agents: [Agent]
        let awayMachines: [Machine]
        let subscriptions: [Subscription]
    }

    private func makeBenchmarkFixture() -> BenchmarkFixture {
        let awayMachines = (0..<20).map { emptyMachine("offline-\($0)", reached: offline) }
        let flows = (0..<100).map { index -> FlowEntry in
            let isDone = index < 40
            let offset: TimeInterval = index == 0 ? -86_400 + 30 * 60 : (isDone ? -3_600 : -600)
            return sampleFlowEntry(
                machine: index == 99 ? "offline-19" : "online-\(index % 5)",
                worktree: UInt64(index + 1),
                state: isDone ? .merged : .running,
                since: baseDate.addingTimeInterval(offset)
            )
        }
        let overnight = (0..<10).map {
            overnightEntry(machine: $0 == 9 ? "offline-19" : "online-\($0 % 5)")
        }
        let agents: [Agent] = (0..<50).map { index -> Agent in
            let machine = index == 49 ? "offline-19" : "online-\(index % 5)"
            let cost = UInt64(index * 1_000)
            return sampleAgent(machine: machine, pid: UInt32(index + 1), sessionCostMicroUsd: cost)
        }
        let subscriptions = [
            Subscription(
                harness: .claudeCode,
                windows: [
                    UsageWindow(
                        label: "5h", usedPermille: 450, resetsAt: baseDate.addingTimeInterval(2_700)
                    ),
                    UsageWindow(
                        label: "7d", usedPermille: 200,
                        resetsAt: baseDate.addingTimeInterval(86_400)),
                ])
        ]
        return BenchmarkFixture(
            flows: flows, overnight: overnight, agents: agents,
            awayMachines: awayMachines, subscriptions: subscriptions)
    }

    private struct SimulationResult {
        let flowRebuildMinutes: [Int]
        let usageRebuildMinutes: [Int]
        let flowVisibleCounts: [Int]
        let subWindowCounts: [Int]
        let elapsed: Duration
    }

    private func runLegacySimulation(_ fixture: BenchmarkFixture) -> SimulationResult {
        var flowRebuildMinutes: [Int] = []
        var usageRebuildMinutes: [Int] = []
        var flowVisibleCounts: [Int] = []
        var subWindowCounts: [Int] = []
        let elapsed = ContinuousClock().measure {
            for minute in 1...60 {
                let tick = baseDate.addingTimeInterval(Double(minute) * 60)
                flowRebuildMinutes.append(minute)
                let visible = fixture.flows.filter { entry in
                    guard entry.flow.state.group == .done, let since = entry.flow.since else {
                        return true
                    }
                    return tick.timeIntervalSince(since) <= 86_400
                }
                _ = visible.contains { entry in
                    fixture.awayMachines.contains { $0.name == entry.machine }
                }
                _ = fixture.overnight.contains { entry in
                    fixture.awayMachines.contains { $0.name == entry.machine }
                }
                flowVisibleCounts.append(visible.count)

                usageRebuildMinutes.append(minute)
                let subs = fixture.subscriptions.compactMap { sub -> Subscription? in
                    let windows = sub.windows.filter { window in
                        guard let reset = window.resetsAt else { return true }
                        return reset > tick
                    }
                    return windows.isEmpty
                        ? nil : Subscription(harness: sub.harness, windows: windows)
                }
                _ = fixture.agents.contains { agent in
                    fixture.awayMachines.contains { $0.name == agent.machine }
                }
                subWindowCounts.append(subs.flatMap(\.windows).count)
            }
        }
        return SimulationResult(
            flowRebuildMinutes: flowRebuildMinutes,
            usageRebuildMinutes: usageRebuildMinutes,
            flowVisibleCounts: flowVisibleCounts,
            subWindowCounts: subWindowCounts,
            elapsed: elapsed
        )
    }

    private func runScopedSimulation(_ fixture: BenchmarkFixture) -> SimulationResult {
        var flowRebuildMinutes: [Int] = []
        var usageRebuildMinutes: [Int] = []
        var flowVisibleCounts: [Int] = []
        var subWindowCounts: [Int] = []
        var flowVisible = FlowsSchedule.visibleFlows(fixture.flows, at: baseDate)
        var flowDeadline = FlowsSchedule.nextDeadline(for: fixture.flows, after: baseDate)
        var activeSubs = UsageSchedule.activeSubscriptions(fixture.subscriptions, at: baseDate)
        var usageDeadline = UsageSchedule.nextDeadline(for: fixture.subscriptions, after: baseDate)
        let elapsed = ContinuousClock().measure {
            for minute in 1...60 {
                let tick = baseDate.addingTimeInterval(Double(minute) * 60)
                if let deadline = flowDeadline, tick > deadline {
                    flowRebuildMinutes.append(minute)
                    flowVisible = FlowsSchedule.visibleFlows(fixture.flows, at: tick)
                    _ = FlowsSchedule.staleStatus(
                        visibleFlows: flowVisible,
                        overnightEntries: fixture.overnight,
                        awayMachines: fixture.awayMachines
                    )
                    flowDeadline = FlowsSchedule.nextDeadline(for: fixture.flows, after: tick)
                }
                flowVisibleCounts.append(flowVisible.count)

                if let deadline = usageDeadline, tick >= deadline {
                    usageRebuildMinutes.append(minute)
                    activeSubs = UsageSchedule.activeSubscriptions(fixture.subscriptions, at: tick)
                    _ = UsageSchedule.hasStaleCosts(
                        inbox: fixture.agents, awayMachines: fixture.awayMachines)
                    usageDeadline = UsageSchedule.nextDeadline(
                        for: fixture.subscriptions, after: tick)
                }
                subWindowCounts.append(activeSubs.flatMap(\.windows).count)
            }
        }
        return SimulationResult(
            flowRebuildMinutes: flowRebuildMinutes,
            usageRebuildMinutes: usageRebuildMinutes,
            flowVisibleCounts: flowVisibleCounts,
            subWindowCounts: subWindowCounts,
            elapsed: elapsed
        )
    }

    @Test func simulated60MinuteTicksEliminateNonExpiringOuterRebuildsAndMatchOutputs() {
        let fixture = makeBenchmarkFixture()
        let legacy = runLegacySimulation(fixture)
        let scoped = runScopedSimulation(fixture)

        #expect(legacy.flowRebuildMinutes.count == 60)
        #expect(legacy.usageRebuildMinutes.count == 60)
        #expect(scoped.flowRebuildMinutes == [31])
        #expect(scoped.usageRebuildMinutes == [45])
        #expect(scoped.flowVisibleCounts == legacy.flowVisibleCounts)
        #expect(scoped.subWindowCounts == legacy.subWindowCounts)
        #expect(legacy.elapsed >= .zero)
        #expect(scoped.elapsed >= .zero)
    }
}
