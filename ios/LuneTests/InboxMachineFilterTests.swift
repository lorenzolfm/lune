import Testing

@testable import Lune

@MainActor
struct InboxMachineFilterTests {
    @Test func retainsSelectionWhenMultipleMachinesRemainAvailable() {
        var filter = InboxMachineFilter()
        #expect(filter.select("mac", availableMachines: ["mac", "linux"]))
        #expect(filter.selection == "mac")
        #expect(filter.shown(in: ["mac", "linux"]) == "mac")
    }

    @Test func clearsSelectionWhenMachineIsRemovedAndDoesNotResurrectOnReturn() {
        var filter = InboxMachineFilter()
        #expect(filter.select("mac", availableMachines: ["mac", "linux"]))

        filter.reconcile(availableMachines: ["linux", "workstation"])
        #expect(filter.selection == nil)
        #expect(filter.shown(in: ["linux", "workstation"]) == nil)

        filter.reconcile(availableMachines: ["linux", "workstation", "mac"])
        #expect(filter.selection == nil)
        #expect(filter.shown(in: ["linux", "workstation", "mac"]) == nil)
    }

    @Test func clearsSelectionWhenMachineCountDropsToOneAndDoesNotResurrect() {
        var filter = InboxMachineFilter()
        #expect(filter.select("mac", availableMachines: ["mac", "linux"]))
        #expect(filter.shown(in: ["mac"]) == nil)

        filter.reconcile(availableMachines: ["mac"])
        #expect(filter.selection == nil)

        filter.reconcile(availableMachines: ["mac", "workstation"])
        #expect(filter.selection == nil)
        #expect(filter.shown(in: ["mac", "workstation"]) == nil)
    }

    @Test func canFilterRequiresAtLeastTwoDistinctNonEmptyMachines() {
        #expect(!InboxMachineFilter.canFilter(availableMachines: []))
        #expect(!InboxMachineFilter.canFilter(availableMachines: ["mac"]))
        #expect(!InboxMachineFilter.canFilter(availableMachines: ["mac", "mac"]))
        #expect(!InboxMachineFilter.canFilter(availableMachines: ["mac", ""]))
        #expect(!InboxMachineFilter.canFilter(availableMachines: ["", ""]))
        #expect(InboxMachineFilter.canFilter(availableMachines: ["mac", "linux"]))
    }

    @Test func selectReportsChangesOnlyForGenuineEffectiveTransitions() {
        var filter = InboxMachineFilter()
        let machines = ["mac", "linux"]

        #expect(!filter.select(nil, availableMachines: machines))
        #expect(filter.select("mac", availableMachines: machines))
        #expect(!filter.select("mac", availableMachines: machines))
        #expect(filter.select("linux", availableMachines: machines))
        #expect(filter.select(nil, availableMachines: machines))
        #expect(!filter.select(nil, availableMachines: machines))
    }

    @Test func selectRejectsUnavailableEmptyAndSingleMachineTargetsWithoutClearingValidSelection() {
        var filter = InboxMachineFilter()
        #expect(!filter.select("mac", availableMachines: []))
        #expect(!filter.select("mac", availableMachines: ["mac"]))
        #expect(!filter.select("", availableMachines: ["", "mac", "linux"]))
        #expect(filter.selection == nil)

        #expect(filter.select("mac", availableMachines: ["mac", "workstation"]))
        #expect(!filter.select("linux", availableMachines: ["mac", "workstation"]))
        #expect(filter.selection == "mac")
        #expect(!filter.select("", availableMachines: ["mac", "workstation"]))
        #expect(filter.selection == "mac")
    }

    @Test func selectReconcilesStaleStoredSelectionWhenRejectingUnavailableTarget() {
        var filter = InboxMachineFilter()
        #expect(filter.select("mac", availableMachines: ["mac", "linux"]))
        #expect(!filter.select("missing", availableMachines: ["linux", "workstation"]))
        #expect(filter.selection == nil)
    }
}
