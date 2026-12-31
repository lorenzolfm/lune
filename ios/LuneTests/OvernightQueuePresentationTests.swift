import LunePhone
import Testing

@testable import Lune

@MainActor
struct OvernightQueuePresentationTests {
    @Test func retryStatusReturnsRetryingWhileMachineIsLoading() {
        #expect(OvernightQueueSection.retryStatus(reached: true, loading: true) == .retrying)
        #expect(OvernightQueueSection.retryStatus(reached: false, loading: true) == .retrying)
    }

    @Test func retryStatusReflectsReachabilityWhenNotLoading() {
        #expect(OvernightQueueSection.retryStatus(reached: true, loading: false) == .ready)
        #expect(OvernightQueueSection.retryStatus(reached: false, loading: false) == .blocked)
    }

    @Test func emptyFlowsShowsLoadingWhileOvernightQueueLoads() {
        #expect(
            FlowsEmptyState(
                hasVisibleFlows: false,
                hasOvernight: false,
                hasOvernightFailures: false,
                isLoadingOvernight: true,
                hasAwayMachines: false
            ) == .loadingOvernight
        )
        #expect(
            FlowsEmptyState(
                hasVisibleFlows: false,
                hasOvernight: false,
                hasOvernightFailures: false,
                isLoadingOvernight: true,
                hasAwayMachines: true
            ) == .loadingOvernight
        )
    }

    @Test func emptyFlowsShowsUnavailableStateOnceLoadingFinishes() {
        #expect(
            FlowsEmptyState(
                hasVisibleFlows: false,
                hasOvernight: false,
                hasOvernightFailures: false,
                isLoadingOvernight: false,
                hasAwayMachines: false
            ) == .noRecentFlows
        )
        #expect(
            FlowsEmptyState(
                hasVisibleFlows: false,
                hasOvernight: false,
                hasOvernightFailures: false,
                isLoadingOvernight: false,
                hasAwayMachines: true
            ) == .incomplete
        )
    }

    @Test func existingContentSuppressesEmptyAndLoadingStates() {
        #expect(
            FlowsEmptyState(
                hasVisibleFlows: true,
                hasOvernight: false,
                hasOvernightFailures: false,
                isLoadingOvernight: true,
                hasAwayMachines: false
            ) == .none
        )
        #expect(
            FlowsEmptyState(
                hasVisibleFlows: false,
                hasOvernight: true,
                hasOvernightFailures: false,
                isLoadingOvernight: true,
                hasAwayMachines: true
            ) == .none
        )
        #expect(
            FlowsEmptyState(
                hasVisibleFlows: false,
                hasOvernight: false,
                hasOvernightFailures: true,
                isLoadingOvernight: true,
                hasAwayMachines: false
            ) == .none
        )
    }

    @Test func isLoadingIgnoresOfflineAndRemovedMachines() async {
        let coordinator = OvernightQueueCoordinator()
        let fetcher = FakeOvernightQueueFetcher()
        let announcements = AnnouncementBus(deliver: { _ in })
        let offline = Reached.unreached(why: Explained("offline"), since: nil)
        let limits = OvernightQueueLimits(
            from: "20:00", until: "08:00", freeGib: 20, perBuildGib: 20, minPercent: 10)
        let emptyQueue = OvernightQueue(orders: [], admission: .open(limits: limits), notices: [])

        let inFlight = Task {
            await coordinator.loadAll(
                on: ["nixos"], keeping: ["nixos"], in: fetcher, announcements: announcements)
        }
        for _ in 0..<100 where fetcher.pendingCount(for: "nixos") == 0 {
            await Task.yield()
        }
        #expect(fetcher.pendingCount(for: "nixos") == 1)

        #expect(coordinator.isLoading(for: [emptyMachine("nixos", reached: .reached)]))
        #expect(!coordinator.isLoading(for: [emptyMachine("nixos", reached: offline)]))
        #expect(!coordinator.isLoading(for: [emptyMachine("nixos", reached: .reaching)]))
        #expect(!coordinator.isLoading(for: [emptyMachine("mac", reached: .reached)]))
        #expect(
            FlowsEmptyState(
                hasVisibleFlows: false,
                hasOvernight: false,
                hasOvernightFailures: false,
                isLoadingOvernight: coordinator.isLoading(
                    for: [emptyMachine("nixos", reached: offline)]),
                hasAwayMachines: true
            ) == .incomplete
        )

        fetcher.resume("nixos", with: .success(emptyQueue))
        await inFlight.value
        #expect(!coordinator.isLoading(for: [emptyMachine("nixos", reached: .reached)]))
    }

    @Test func retryGuardsReachabilityAndSuppressesDuplicateInFlightRetries() async throws {
        let coordinator = OvernightQueueCoordinator()
        let fetcher = FakeOvernightQueueFetcher()
        let announcements = AnnouncementBus(deliver: { _ in })
        let limits = OvernightQueueLimits(
            from: "20:00", until: "08:00", freeGib: 20, perBuildGib: 20, minPercent: 10)
        let emptyQueue = OvernightQueue(orders: [], admission: .open(limits: limits), notices: [])

        let blocked = coordinator.retry(
            on: "nixos", reached: false, in: fetcher, announcements: announcements,
            onSensory: { _ in })
        #expect(blocked == nil)
        #expect(coordinator.loading.isEmpty)
        #expect(fetcher.callCount(for: "nixos") == 0)

        let first = try #require(
            coordinator.retry(
                on: "nixos", reached: true, in: fetcher, announcements: announcements,
                onSensory: { _ in }))
        #expect(coordinator.loading == ["nixos"])

        let duplicate = coordinator.retry(
            on: "nixos", reached: true, in: fetcher, announcements: announcements,
            onSensory: { _ in })
        #expect(duplicate == nil)

        for _ in 0..<100 where fetcher.pendingCount(for: "nixos") == 0 {
            await Task.yield()
        }
        #expect(fetcher.pendingCount(for: "nixos") == 1)
        fetcher.resume("nixos", with: .success(emptyQueue))
        await first.value

        #expect(fetcher.callCount(for: "nixos") == 1)
        #expect(coordinator.loading.isEmpty)
    }
}
