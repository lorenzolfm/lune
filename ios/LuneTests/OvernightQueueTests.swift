import Foundation
import LunePhone
import Testing

@testable import Lune

@MainActor
struct OvernightQueueTests {
    private let limits = OvernightQueueLimits(
        from: "20:00", until: "08:00", freeGib: 20, perBuildGib: 20, minPercent: 10)

    private func entry(
        _ states: [OvernightOrderState], admission: OvernightAdmission? = nil,
        notices: [String] = []
    ) -> OvernightQueueEntry {
        let orders = states.enumerated().map { index, state in
            OvernightOrder(
                issueUrl: "https://github.com/o/r/issues/\(index + 1)", repository: "o/r",
                issueNumber: UInt32(index + 1), night: "2026-06-01", state: state)
        }
        return OvernightQueueEntry(
            machine: "nixos",
            queue: OvernightQueue(
                orders: orders, admission: admission ?? .open(limits: limits), notices: notices))
    }

    @Test func anEmptyQueueLeavesTheEmptyFlowsMessageAlone() {
        #expect(!entry([]).hasContent)
        #expect(entry([]).limits == nil)
        #expect(entry([], notices: ["brief_at ignored"]).hasContent)
        #expect(entry([], admission: .stopped(why: "settings")).hasContent)
        #expect(entry([.queued]).hasContent)
        #expect(entry([.queued]).limits == limits)
    }

    @Test func onlyAnOrderLeftForReviewNeedsYou() {
        #expect(!entry([.queued, .held(why: "low disk"), .starting]).needsYou)
        #expect(entry([.queued, .held(why: "low disk"), .starting]).needsYouCount == 0)
        #expect(entry([.queued, .left(why: "issue closed")]).needsYou)
        #expect(entry([.queued, .left(why: "issue closed")]).needsYouCount == 1)
    }

    @Test func destructiveConfirmationNamesOvernightOrderAndMachine() {
        let single = DestructiveConfirmation.removeOvernightOrder("#7 · o/r", on: "nixos") {}
        #expect(single.title.contains("#7 · o/r"))
        #expect(single.message.contains("nixos"))

        let bulk = DestructiveConfirmation.clearOvernightOrders(count: 2, on: "nixos") {}
        #expect(bulk.title.contains("2 orders"))
        #expect(bulk.title.contains("nixos"))
        #expect(bulk.actionTitle == "Clear orders that need you")
    }

    @Test func overnightOrderCanRemoveAndIssueURLValidation() {
        let valid = OvernightOrder(
            issueUrl: "https://github.com/o/r/issues/7",
            repository: "o/r",
            issueNumber: 7,
            night: "2026-06-01",
            state: .queued
        )
        #expect(valid.canRemove)
        #expect(valid.issueURL?.absoluteString == "https://github.com/o/r/issues/7")

        let starting = OvernightOrder(
            issueUrl: "javascript:alert(1)",
            repository: "o/r",
            issueNumber: 8,
            night: "2026-06-01",
            state: .starting
        )
        #expect(!starting.canRemove)
        #expect(starting.issueURL == nil)

        let httpOnly = OvernightOrder(
            issueUrl: "http://github.com/o/r/issues/9",
            repository: "o/r",
            issueNumber: 9,
            night: "2026-06-01",
            state: .held(why: "disk")
        )
        #expect(httpOnly.canRemove)
        #expect(httpOnly.issueURL == nil)
    }

    @Test func overnightOrderGatesMenuAndSwipeActionsByIssueURLStateReachabilityAndBusy() {
        let withURLAndRemovable = OvernightOrder(
            issueUrl: "https://github.com/o/r/issues/7",
            repository: "o/r",
            issueNumber: 7,
            night: "2026-06-01",
            state: .queued
        )
        #expect(withURLAndRemovable.isRemoveEnabled(reached: true))
        #expect(withURLAndRemovable.isRemoveEnabled(reached: true, busy: false))
        #expect(!withURLAndRemovable.isRemoveEnabled(reached: true, busy: true))
        #expect(!withURLAndRemovable.isRemoveEnabled(reached: false, busy: false))
        #expect(!withURLAndRemovable.isRemoveEnabled(reached: false, busy: true))
        #expect(withURLAndRemovable.hasEnabledMenuActions(reached: true, busy: false))
        #expect(withURLAndRemovable.hasEnabledMenuActions(reached: true, busy: true))
        #expect(withURLAndRemovable.hasEnabledMenuActions(reached: false, busy: false))
        #expect(withURLAndRemovable.hasEnabledMenuActions(reached: false, busy: true))

        let removeOnly = OvernightOrder(
            issueUrl: "http://github.com/o/r/issues/9",
            repository: "o/r",
            issueNumber: 9,
            night: "2026-06-01",
            state: .held(why: "disk")
        )
        #expect(removeOnly.isRemoveEnabled(reached: true, busy: false))
        #expect(!removeOnly.isRemoveEnabled(reached: true, busy: true))
        #expect(!removeOnly.isRemoveEnabled(reached: false, busy: false))
        #expect(!removeOnly.isRemoveEnabled(reached: false, busy: true))
        #expect(removeOnly.hasEnabledMenuActions(reached: true))
        #expect(removeOnly.hasEnabledMenuActions(reached: true, busy: false))
        #expect(!removeOnly.hasEnabledMenuActions(reached: true, busy: true))
        #expect(!removeOnly.hasEnabledMenuActions(reached: false, busy: false))
        #expect(!removeOnly.hasEnabledMenuActions(reached: false, busy: true))

        let startingWithURL = OvernightOrder(
            issueUrl: "https://github.com/o/r/issues/10",
            repository: "o/r",
            issueNumber: 10,
            night: "2026-06-01",
            state: .starting
        )
        #expect(!startingWithURL.isRemoveEnabled(reached: true, busy: false))
        #expect(!startingWithURL.isRemoveEnabled(reached: false, busy: false))
        #expect(startingWithURL.hasEnabledMenuActions(reached: true, busy: false))
        #expect(startingWithURL.hasEnabledMenuActions(reached: true, busy: true))
        #expect(startingWithURL.hasEnabledMenuActions(reached: false, busy: false))

        let startingWithoutURL = OvernightOrder(
            issueUrl: "javascript:alert(1)",
            repository: "o/r",
            issueNumber: 11,
            night: "2026-06-01",
            state: .starting
        )
        #expect(!startingWithoutURL.isRemoveEnabled(reached: true, busy: false))
        #expect(!startingWithoutURL.isRemoveEnabled(reached: false, busy: false))
        #expect(!startingWithoutURL.hasEnabledMenuActions(reached: true, busy: false))
        #expect(!startingWithoutURL.hasEnabledMenuActions(reached: false, busy: false))
    }

    @Test func coordinatorRejectsRemoveAndPruneWhenHostIsOffline() async throws {
        let offline = Reached.unreached(why: Explained("offline"), since: nil)
        try await withLuned(
            watching: "other", machines: [emptyMachine("nixos", reached: offline)]
        ) { luned in
            let coordinator = OvernightQueueCoordinator()
            var failures: [String] = []
            let feedback = FlowControlFeedback(
                announcements: AnnouncementBus(),
                onSensory: { _ in },
                onFailure: { failures.append($0) }
            )
            let order = OvernightOrder(
                issueUrl: "https://github.com/o/r/issues/7",
                repository: "o/r",
                issueNumber: 7,
                night: "2026-06-01",
                state: .queued
            )

            coordinator.remove(order, on: "nixos", in: luned, feedback: feedback)
            coordinator.prune(on: "nixos", in: luned, feedback: feedback)

            #expect(failures.count == 2)
            #expect(failures.allSatisfy { $0.contains("nixos is offline") })
            #expect(coordinator.busyOrders.isEmpty)
            #expect(coordinator.pruningMachines.isEmpty)
            #expect(coordinator.errors["nixos"] == nil)
        }
    }

    @Test func coordinatorSkipsForcedReloadAfterFailureWhenHostIsUnreachable() async throws {
        let offline = Reached.unreached(why: Explained("offline"), since: nil)
        try await withLuned(
            watching: "other", machines: [emptyMachine("nixos", reached: offline)]
        ) { offlineLuned in
            let offlineCoordinator = OvernightQueueCoordinator()
            await offlineCoordinator.reloadIfReached(
                on: "nixos", in: offlineLuned, announcements: AnnouncementBus())
            #expect(offlineCoordinator.errors["nixos"] == nil)
            #expect(offlineCoordinator.loading.isEmpty)
        }

        try await withLuned(
            watching: "other", machines: [emptyMachine("nixos", reached: .reaching)]
        ) { reachingLuned in
            let reachingCoordinator = OvernightQueueCoordinator()
            await reachingCoordinator.reloadIfReached(
                on: "nixos", in: reachingLuned, announcements: AnnouncementBus())
            #expect(reachingCoordinator.errors["nixos"] == nil)
            #expect(reachingCoordinator.loading.isEmpty)
        }

        try await withLuned(
            watching: "other", machines: [emptyMachine("nixos", reached: .reached)]
        ) { onlineLuned in
            let onlineCoordinator = OvernightQueueCoordinator()
            await onlineCoordinator.reloadIfReached(
                on: "nixos", in: onlineLuned, announcements: AnnouncementBus())
            #expect(onlineCoordinator.errors["nixos"] != nil)
            #expect(onlineCoordinator.loading.isEmpty)
        }
    }
}

@MainActor
struct OvernightQueueCoordinatorTests {
    private let limits = OvernightQueueLimits(
        from: "20:00", until: "08:00", freeGib: 20, perBuildGib: 20, minPercent: 10)

    private func queue(_ states: [OvernightOrderState]) -> OvernightQueue {
        let orders = states.enumerated().map { index, state in
            OvernightOrder(
                issueUrl: "https://github.com/o/r/issues/\(index + 1)", repository: "o/r",
                issueNumber: UInt32(index + 1), night: "2026-06-01", state: state)
        }
        return OvernightQueue(orders: orders, admission: .open(limits: limits), notices: [])
    }

    @Test func onlyAVisibleActiveScreenWithReachedMachinesLoads() {
        #expect(
            OvernightQueueRefresh(visible: true, active: true, reached: ["nixos"])
                == .load(["nixos"]))
        #expect(
            OvernightQueueRefresh(visible: true, active: true, reached: ["nixos", "mac"])
                == .load(["nixos", "mac"]))
        #expect(OvernightQueueRefresh(visible: false, active: true, reached: ["nixos"]) == .idle)
        #expect(OvernightQueueRefresh(visible: true, active: false, reached: ["nixos"]) == .idle)
        #expect(OvernightQueueRefresh(visible: false, active: false, reached: ["nixos"]) == .idle)
        #expect(OvernightQueueRefresh(visible: true, active: true, reached: []) == .idle)
    }

    @Test func loadAllCoalescesConcurrentReloads() async {
        let coordinator = OvernightQueueCoordinator()
        let fetcher = FakeOvernightQueueFetcher()
        let announcements = AnnouncementBus(deliver: { _ in })
        let firstQueue = queue([.queued])
        let secondQueue = queue([.queued, .left(why: "needs review")])

        let inFlight = Task {
            await coordinator.loadAll(
                on: ["nixos"], keeping: ["nixos"], in: fetcher, announcements: announcements)
        }
        await waitUntil {
            fetcher.pendingCount(for: "nixos") == 1 && coordinator.loading == ["nixos"]
        }

        await coordinator.loadAll(
            on: ["nixos"], keeping: ["nixos"], in: fetcher, announcements: announcements)
        await coordinator.loadAll(
            on: ["nixos"], keeping: ["nixos"], in: fetcher, announcements: announcements)
        fetcher.resume("nixos", with: .success(firstQueue))
        await waitUntil { fetcher.pendingCount(for: "nixos") == 1 }
        fetcher.resume("nixos", with: .success(secondQueue))
        await inFlight.value

        #expect(fetcher.callCount(for: "nixos") == 2)
        #expect(coordinator.queues["nixos"] == secondQueue)
        #expect(coordinator.loading.isEmpty)
    }

    @Test func cancelledLoadCleansUpLoadingStateAndAllowsFollowUpReload() async {
        let coordinator = OvernightQueueCoordinator()
        let fetcher = FakeOvernightQueueFetcher()
        let announcements = AnnouncementBus(deliver: { _ in })
        let initialQueue = queue([.queued])
        let staleQueue = queue([.left(why: "stale")])
        let freshQueue = queue([.starting])

        await loadSingle(
            coordinator, fetcher: fetcher, announcements: announcements,
            result: .success(initialQueue))
        #expect(coordinator.queues["nixos"] == initialQueue)

        let cancelledSuccess = Task {
            await coordinator.loadAll(
                on: ["nixos"], keeping: ["nixos"], in: fetcher, announcements: announcements)
        }
        await waitUntil {
            fetcher.pendingCount(for: "nixos") == 1 && coordinator.loading == ["nixos"]
        }
        cancelledSuccess.cancel()
        fetcher.resume("nixos", with: .success(staleQueue))
        await cancelledSuccess.value
        #expect(coordinator.loading.isEmpty)
        #expect(coordinator.queues["nixos"] == initialQueue)
        #expect(coordinator.errors["nixos"] == nil)

        let cancelledFailure = Task {
            await coordinator.loadAll(
                on: ["nixos"], keeping: ["nixos"], in: fetcher, announcements: announcements)
        }
        await waitUntil {
            fetcher.pendingCount(for: "nixos") == 1 && coordinator.loading == ["nixos"]
        }
        cancelledFailure.cancel()
        fetcher.resume("nixos", with: .failure(FakeOvernightError.disconnected))
        await cancelledFailure.value
        #expect(coordinator.loading.isEmpty)
        #expect(coordinator.queues["nixos"] == initialQueue)
        #expect(coordinator.errors["nixos"] == nil)

        await loadSingle(
            coordinator, fetcher: fetcher, announcements: announcements,
            result: .success(freshQueue))
        #expect(coordinator.loading.isEmpty)
        #expect(coordinator.queues["nixos"] == freshQueue)
        #expect(coordinator.errors["nixos"] == nil)
    }

    @Test func aReloadAskedOfACancelledLoadStillRuns() async {
        let coordinator = OvernightQueueCoordinator()
        let fetcher = FakeOvernightQueueFetcher()
        let announcements = AnnouncementBus(deliver: { _ in })
        let staleQueue = queue([.left(why: "stale")])
        let freshQueue = queue([.starting])

        let left = Task {
            await coordinator.loadAll(
                on: ["nixos"], keeping: ["nixos"], in: fetcher, announcements: announcements)
        }
        await waitUntil { fetcher.pendingCount(for: "nixos") == 1 }
        left.cancel()
        await coordinator.loadAll(
            on: ["nixos"], keeping: ["nixos"], in: fetcher, announcements: announcements)
        fetcher.resume("nixos", with: .success(staleQueue))
        await left.value
        #expect(coordinator.queues["nixos"] == nil)

        await waitUntil { fetcher.pendingCount(for: "nixos") == 1 }
        fetcher.resume("nixos", with: .success(freshQueue))
        await waitUntil { coordinator.loading.isEmpty }
        #expect(fetcher.callCount(for: "nixos") == 2)
        #expect(coordinator.queues["nixos"] == freshQueue)
        #expect(coordinator.errors["nixos"] == nil)
    }

    private func loadSingle(
        _ coordinator: OvernightQueueCoordinator,
        fetcher: FakeOvernightQueueFetcher,
        announcements: AnnouncementBus,
        result: Result<OvernightQueue?, Error>
    ) async {
        let task = Task {
            await coordinator.loadAll(
                on: ["nixos"], keeping: ["nixos"], in: fetcher, announcements: announcements)
        }
        await waitUntil { fetcher.pendingCount(for: "nixos") == 1 }
        fetcher.resume("nixos", with: result)
        await task.value
    }

    private func waitUntil(_ condition: () -> Bool) async {
        for _ in 0..<100 where !condition() {
            await Task.yield()
        }
        #expect(condition())
    }
}

private enum FakeOvernightError: Error {
    case disconnected
}

private final class FakeOvernightQueueFetcher: OvernightQueueFetching {
    private var calls: [String: Int] = [:]
    private var pending: [String: [CheckedContinuation<OvernightQueue?, Error>]] = [:]

    func overnightQueue(on machine: String) async throws -> OvernightQueue? {
        calls[machine, default: 0] += 1
        return try await withCheckedThrowingContinuation { continuation in
            pending[machine, default: []].append(continuation)
        }
    }

    func callCount(for machine: String) -> Int {
        calls[machine, default: 0]
    }

    func pendingCount(for machine: String) -> Int {
        pending[machine]?.count ?? 0
    }

    func resume(_ machine: String, with result: Result<OvernightQueue?, Error>) {
        guard var list = pending[machine], !list.isEmpty else {
            Issue.record("expected a pending overnight fetch for \(machine)")
            return
        }
        let next = list.removeFirst()
        pending[machine] = list
        next.resume(with: result)
    }
}
