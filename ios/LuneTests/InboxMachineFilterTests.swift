import Foundation
import LunePhone
import Testing

@testable import Lune

@MainActor
struct InboxMachineFilterTests {
    @Test func retainsSelectionWhenMultipleMachinesRemainAvailable() {
        var filter = InboxMachineFilter()
        let selectsMac = filter.select("mac", availableMachines: ["mac", "linux"])
        #expect(selectsMac)
        #expect(filter.selection == "mac")
        #expect(filter.shown(in: ["mac", "linux"]) == "mac")
    }

    @Test func clearsSelectionWhenMachineIsRemovedAndDoesNotResurrectOnReturn() {
        var filter = InboxMachineFilter()
        let selectsMac = filter.select("mac", availableMachines: ["mac", "linux"])
        #expect(selectsMac)

        filter.reconcile(availableMachines: ["linux", "workstation"])
        #expect(filter.selection == nil)
        #expect(filter.shown(in: ["linux", "workstation"]) == nil)

        filter.reconcile(availableMachines: ["linux", "workstation", "mac"])
        #expect(filter.selection == nil)
        #expect(filter.shown(in: ["linux", "workstation", "mac"]) == nil)
    }

    @Test func clearsSelectionWhenMachineCountDropsToOneAndDoesNotResurrect() {
        var filter = InboxMachineFilter()
        let selectsMac = filter.select("mac", availableMachines: ["mac", "linux"])
        #expect(selectsMac)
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

        let changes = [nil, "mac", "mac", "linux", nil, nil].map {
            filter.select($0, availableMachines: machines)
        }
        #expect(changes == [false, true, false, true, true, false])
    }

    @Test func selectRejectsUnavailableEmptyAndSingleMachineTargetsWithoutClearingValidSelection() {
        var filter = InboxMachineFilter()
        let selectsWithNoMachines = filter.select("mac", availableMachines: [])
        let selectsOnlyMachine = filter.select("mac", availableMachines: ["mac"])
        let selectsEmptyName = filter.select("", availableMachines: ["", "mac", "linux"])
        #expect(!selectsWithNoMachines)
        #expect(!selectsOnlyMachine)
        #expect(!selectsEmptyName)
        #expect(filter.selection == nil)

        let machines = ["mac", "workstation"]
        let selectsMac = filter.select("mac", availableMachines: machines)
        let selectsUnavailable = filter.select("linux", availableMachines: machines)
        #expect(selectsMac)
        #expect(!selectsUnavailable)
        #expect(filter.selection == "mac")
        let clearsWithEmptyName = filter.select("", availableMachines: machines)
        #expect(!clearsWithEmptyName)
        #expect(filter.selection == "mac")
    }

    @Test func selectReconcilesStaleStoredSelectionWhenRejectingUnavailableTarget() {
        var filter = InboxMachineFilter()
        let selectsMac = filter.select("mac", availableMachines: ["mac", "linux"])
        let selectsMissing = filter.select(
            "missing", availableMachines: ["linux", "workstation"])
        #expect(selectsMac)
        #expect(!selectsMissing)
        #expect(filter.selection == nil)
    }

    @Test func hiddenAttentionCountMatchesGlobalBadgeDifferenceAcrossMachines() {
        let model = Model(
            machines: [
                emptyMachine("mac", reached: .reached),
                emptyMachine("linux", reached: .reached),
                emptyMachine("workstation", reached: .reached),
            ],
            inbox: [
                sampleAgent(
                    machine: "mac", pid: 1,
                    status: .waiting(why: .input, message: "Reply"), mark: .waiting),
                sampleAgent(
                    machine: "linux", pid: 2,
                    status: .waiting(why: .permission, message: "Approve"), mark: .waiting),
                sampleAgent(
                    machine: "linux", pid: 3,
                    status: .busy, mark: .busy),
                sampleAgent(
                    machine: "workstation", pid: 4,
                    status: .waiting(why: .dialog, message: "Choose"), mark: .waiting),
            ],
            flows: [],
            needs: [
                Need(
                    id: 1, machine: "mac", project: "lune", what: "check", action: "review",
                    since: Date(timeIntervalSince1970: 100), terminal: nil),
                Need(
                    id: 2, machine: "linux", project: "lune", what: "approve", action: "run",
                    since: Date(timeIntervalSince1970: 200), terminal: nil),
            ],
            subscriptions: [])
        let indexed = IndexedModel(model)
        let layout = indexed.inboxLayout

        #expect(indexed.waitingBadgeCount == 5)

        let macVisible = layout.partition(only: "mac").attentionCount
        let macHidden = layout.hiddenAttentionCount(only: "mac")
        #expect(macVisible == 2)
        #expect(macHidden == 3)
        #expect(macVisible + macHidden == indexed.waitingBadgeCount)

        let linuxVisible = layout.partition(only: "linux").attentionCount
        let linuxHidden = layout.hiddenAttentionCount(only: "linux")
        #expect(linuxVisible == 2)
        #expect(linuxHidden == 3)
        #expect(linuxVisible + linuxHidden == indexed.waitingBadgeCount)

        let workstationVisible = layout.partition(only: "workstation").attentionCount
        let workstationHidden = layout.hiddenAttentionCount(only: "workstation")
        #expect(workstationVisible == 1)
        #expect(workstationHidden == 4)
        #expect(workstationVisible + workstationHidden == indexed.waitingBadgeCount)
    }

    @Test func hiddenAttentionCountIsZeroWhenOtherMachinesOnlyHaveBusyAgents() {
        let model = Model(
            machines: [
                emptyMachine("mac", reached: .reached),
                emptyMachine("linux", reached: .reached),
            ],
            inbox: [
                sampleAgent(
                    machine: "mac", pid: 1,
                    status: .waiting(why: .input, message: "Reply"), mark: .waiting),
                sampleAgent(
                    machine: "linux", pid: 2,
                    status: .busy, mark: .busy),
            ],
            flows: [],
            needs: [],
            subscriptions: [])
        let layout = IndexedModel(model).inboxLayout

        #expect(layout.hiddenAttentionCount(only: "mac") == 0)
        #expect(layout.hiddenAttentionCount(only: "linux") == 1)
    }

    @Test func activeFilterBannerPresentationFormatsHiddenSummaryAndAccessibilityLabel() {
        let noneHidden = InboxActiveFilterBannerPresentation(
            machine: "mac", hiddenAttentionCount: 0)
        #expect(noneHidden.hiddenSummary == nil)
        #expect(noneHidden.statusAccessibilityLabel == "Filtered to mac")

        let oneHidden = InboxActiveFilterBannerPresentation(
            machine: "mac", hiddenAttentionCount: 1)
        #expect(oneHidden.hiddenSummary == "1 waiting on other machines")
        #expect(
            oneHidden.statusAccessibilityLabel
                == "Filtered to mac, 1 waiting on other machines")

        let manyHidden = InboxActiveFilterBannerPresentation(
            machine: "linux", hiddenAttentionCount: 3)
        #expect(manyHidden.hiddenSummary == "3 waiting on other machines")
        #expect(
            manyHidden.statusAccessibilityLabel
                == "Filtered to linux, 3 waiting on other machines")
    }

    @Test func waitingEmptyStateNamesFilteredOfflineHostAndPreservesOtherVariants() {
        let filteredOffline = InboxWaitingEmptyState(only: "mac", hasAwayMachines: true)
        #expect(filteredOffline.title == "Waiting status incomplete")
        #expect(filteredOffline.systemImage == "wifi.exclamationmark")
        #expect(
            filteredOffline.description
                == "Waiting agents on mac will appear here when it reconnects.")

        let unfilteredOffline = InboxWaitingEmptyState(only: nil, hasAwayMachines: true)
        #expect(unfilteredOffline.title == "Waiting status incomplete")
        #expect(unfilteredOffline.systemImage == "wifi.exclamationmark")
        #expect(
            unfilteredOffline.description
                == "Waiting agents will appear here when machines reconnect.")

        let filteredOnline = InboxWaitingEmptyState(only: "mac", hasAwayMachines: false)
        #expect(filteredOnline.title == "No agents waiting")
        #expect(filteredOnline.systemImage == "tray")
        #expect(filteredOnline.description == "No agents on mac are waiting for a reply.")

        let unfilteredOnline = InboxWaitingEmptyState(only: nil, hasAwayMachines: false)
        #expect(unfilteredOnline.title == "No agents waiting")
        #expect(unfilteredOnline.systemImage == "tray")
        #expect(unfilteredOnline.description == "Agents that need a reply will appear here.")
    }
}
