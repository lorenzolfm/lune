import Testing

@testable import Lune

@MainActor
struct InboxMachineFilterTests {
    @Test func retainsSelectionWhenMachineRemainsAvailable() {
        let selected = InboxMachineFilter.reconciled(
            selection: "mac", availableMachines: ["mac", "linux"])
        #expect(selected == "mac")
    }

    @Test func clearsSelectionWhenMachineIsRemoved() {
        let selected = InboxMachineFilter.reconciled(
            selection: "mac", availableMachines: ["linux", "workstation"])
        #expect(selected == nil)
    }

    @Test func keepsClearedSelectionNilWhenRemovedMachineNameReturns() {
        var selection: String? = "mac"
        selection = InboxMachineFilter.reconciled(
            selection: selection, availableMachines: ["linux", "workstation"])
        #expect(selection == nil)

        selection = InboxMachineFilter.reconciled(
            selection: selection, availableMachines: ["linux", "workstation", "mac"])
        #expect(selection == nil)
    }

    @Test func returnsNilForEmptyMachineList() {
        #expect(InboxMachineFilter.reconciled(selection: "mac", availableMachines: []) == nil)
        #expect(InboxMachineFilter.reconciled(selection: nil, availableMachines: []) == nil)
    }

    @Test func returnsNilWhenSelectionIsNil() {
        #expect(
            InboxMachineFilter.reconciled(selection: nil, availableMachines: ["mac", "linux"])
                == nil)
    }
}
