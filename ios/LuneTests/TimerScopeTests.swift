import Foundation
import LunePhone
import SwiftUI
import Testing
import UIKit

@testable import Lune

@MainActor
struct TimerScopeTests {
    private let now = Date(timeIntervalSince1970: 1_700_000_000)

    @Test func replacingAPendingDeadlineWithAnElapsedOneCatchesUpToWallTime() async throws {
        let scene = try #require(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        let initial = now
        let updates = LockedBox<[Date]>([])
        let reference = Binding(
            get: { updates.withLock { $0.last ?? initial } },
            set: { date in updates.withLock { $0.append(date) } })
        let future = Date().addingTimeInterval(3_600)
        let host = UIHostingController(
            rootView: Color.clear.advancesReferenceDate(reference, at: future))
        window.rootViewController = host
        window.isHidden = false
        defer { window.isHidden = true }
        host.view.layoutIfNeeded()
        #expect(updates.withLock { $0.isEmpty })

        let replacementTime = Date()
        host.rootView = Color.clear.advancesReferenceDate(
            reference, at: initial.addingTimeInterval(60))
        for _ in 0..<200 where updates.withLock({ $0.isEmpty }) {
            try await Task.sleep(for: .milliseconds(10))
        }
        let dates = updates.withLock { $0 }
        #expect(dates.count == 1)
        let advanced = try #require(dates.first)
        #expect(advanced >= replacementTime)
        #expect(advanced < future)
    }

    @Test func onlyVisibleDoneFlowsWithKnownDatesScheduleUpdates() {
        let running = sampleFlowEntry(
            worktree: 1, state: .running, since: now.addingTimeInterval(-200_000))
        let undated = sampleFlowEntry(worktree: 2, state: .merged, since: nil)
        let expired = sampleFlowEntry(
            worktree: 3, state: .reviewed, since: now.addingTimeInterval(-86_401))

        #expect(FlowsSchedule([], at: now).nextDeadline == nil)
        let schedule = FlowsSchedule([running, undated, expired], at: now)
        #expect(schedule.visibleFlows.map(\.worktree) == [1, 2])
        #expect(schedule.nextDeadline == nil)
    }

    @Test func doneFlowsExpireJustAfter24HoursWithoutSkippingNearbyDeadlines() throws {
        let since = now.addingTimeInterval(-86_400)
        let later = sampleFlowEntry(
            worktree: 1, state: .readyToMerge, since: since.addingTimeInterval(0.0005))
        let first = sampleFlowEntry(worktree: 2, state: .merged, since: since)
        let tied = sampleFlowEntry(worktree: 3, state: .reviewed, since: since)
        let flows = [later, first, tied]

        let before = FlowsSchedule(flows, at: now.addingTimeInterval(-1))
        let boundary = FlowsSchedule(flows, at: now)
        #expect(boundary.visibleFlows.map(\.worktree) == [1, 2, 3])
        #expect(before.nextDeadline == boundary.nextDeadline)
        let firstDeadline = try #require(boundary.nextDeadline)
        #expect(firstDeadline > now)

        let remaining = FlowsSchedule(flows, at: firstDeadline)
        #expect(remaining.visibleFlows.map(\.worktree) == [1])
        let lastDeadline = try #require(remaining.nextDeadline)
        #expect(lastDeadline > firstDeadline)
        let finished = FlowsSchedule(flows, at: lastDeadline)
        #expect(finished.visibleFlows.isEmpty)
        #expect(finished.nextDeadline == nil)
    }

    @Test func usageSkipsUnknownAndPastResetsAndDropsEmptySubscriptions() {
        let subscriptions = [
            Subscription(harness: .codex, windows: []),
            Subscription(
                harness: .claudeCode,
                windows: [
                    UsageWindow(label: "open", usedPermille: 100, resetsAt: nil),
                    UsageWindow(
                        label: "past", usedPermille: 200, resetsAt: now.addingTimeInterval(-10)),
                    UsageWindow(label: "exact", usedPermille: 300, resetsAt: now),
                ]),
        ]
        #expect(UsageSchedule([], at: now).nextDeadline == nil)
        let schedule = UsageSchedule(subscriptions, at: now)
        #expect(schedule.activeSubscriptions.map(\.harness) == [.claudeCode])
        #expect(schedule.activeSubscriptions.flatMap(\.windows).map(\.label) == ["open"])
        #expect(schedule.nextDeadline == nil)
    }

    @Test func usageExpiresTiedWindowsAtResetThenSchedulesTheNextReset() {
        let soon = now.addingTimeInterval(300)
        let later = now.addingTimeInterval(1_800)
        let subscriptions = [
            Subscription(
                harness: .claudeCode,
                windows: [
                    UsageWindow(label: "7d", usedPermille: 100, resetsAt: later),
                    UsageWindow(label: "5h", usedPermille: 200, resetsAt: soon),
                ]),
            Subscription(
                harness: .codex,
                windows: [UsageWindow(label: "daily", usedPermille: 300, resetsAt: soon)]),
        ]
        let before = UsageSchedule(subscriptions, at: now)
        #expect(before.activeSubscriptions == subscriptions)
        #expect(before.nextDeadline == soon)

        let atReset = UsageSchedule(subscriptions, at: soon)
        #expect(atReset.activeSubscriptions.map(\.harness) == [.claudeCode])
        #expect(atReset.activeSubscriptions.flatMap(\.windows).map(\.label) == ["7d"])
        #expect(atReset.nextDeadline == later)

        let finished = UsageSchedule(subscriptions, at: later)
        #expect(finished.activeSubscriptions.isEmpty)
        #expect(finished.nextDeadline == nil)
    }
}
