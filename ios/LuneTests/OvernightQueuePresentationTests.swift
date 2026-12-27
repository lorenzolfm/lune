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
}
