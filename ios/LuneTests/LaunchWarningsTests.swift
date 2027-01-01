import LunePhone
import Testing

@testable import Lune

@MainActor
struct LaunchWarningsTests {
    @Test func dismissFiltersByMachineAndHidesDismissedWarnings() {
        let nixosWarning = LaunchWarning(
            machine: "nixos", pid: 10, number: 1, text: "local mcp failed")
        let macWarning = LaunchWarning(
            machine: "mac", pid: 20, number: 2, text: "remote mcp failed")
        let macNew = LaunchWarning(
            machine: "mac", pid: 20, number: 3, text: "another warning")

        var dismissals = LaunchWarningDismissals()
        #expect(
            dismissals.visible(in: [nixosWarning, macWarning], machineFilter: nil) == [
                nixosWarning, macWarning,
            ])
        #expect(
            dismissals.visible(in: [nixosWarning, macWarning], machineFilter: "mac") == [
                macWarning
            ])

        dismissals.dismiss(nixosWarning.identity)
        dismissals.dismiss(macWarning.identity)
        #expect(
            dismissals.visible(in: [nixosWarning, macWarning, macNew], machineFilter: nil) == [
                macNew
            ])
    }

    @Test func dismissReturnsTrueOnceAndFalseForDuplicateID() {
        let warning = LaunchWarning(
            machine: "mac", pid: 20, number: 1, text: "mcp skipped")
        var dismissals = LaunchWarningDismissals()

        let dismissesOnce = dismissals.dismiss(warning.identity)
        let dismissesTwice = dismissals.dismiss(warning.identity)
        #expect(dismissesOnce)
        #expect(!dismissesTwice)
    }

    @Test func reconcilePrunesExpiredWarningsOnlyWhenMachineIsReached() {
        let nixosWarning = LaunchWarning(
            machine: "nixos", pid: 10, number: 1, text: "local mcp failed")
        let macWarning = LaunchWarning(
            machine: "mac", pid: 20, number: 2, text: "remote mcp failed")

        var dismissals = LaunchWarningDismissals()
        dismissals.dismiss(nixosWarning.identity)
        dismissals.dismiss(macWarning.identity)

        let macOffline = Model(
            machines: [
                emptyMachine("nixos", reached: .reached),
                emptyMachine("mac", reached: .unreached(why: Explained("offline"), since: nil)),
            ],
            inbox: [],
            flows: [],
            needs: [],
            subscriptions: [],
            launchWarnings: []
        )
        dismissals.reconcile(model: macOffline)
        #expect(!dismissals.dismissed.contains(nixosWarning.identity))
        #expect(dismissals.dismissed.contains(macWarning.identity))

        let macReconnectedStillCarryingWarning = Model(
            machines: [emptyMachine("mac", reached: .reached)],
            inbox: [],
            flows: [],
            needs: [],
            subscriptions: [],
            launchWarnings: [macWarning]
        )
        dismissals.reconcile(model: macReconnectedStillCarryingWarning)
        #expect(
            dismissals.visible(
                in: macReconnectedStillCarryingWarning.launchWarnings, machineFilter: nil
            ).isEmpty)

        let macReconnectedExpired = Model(
            machines: [emptyMachine("mac", reached: .reached)],
            inbox: [],
            flows: [],
            needs: [],
            subscriptions: [],
            launchWarnings: []
        )
        dismissals.reconcile(model: macReconnectedExpired)
        #expect(dismissals.dismissed.isEmpty)
    }

    @Test func reconcilePrunesDismissedWarningsForRemovedMachines() {
        let warning = LaunchWarning(machine: "old-host", pid: 7, number: 1, text: "mcp error")
        var dismissals = LaunchWarningDismissals()
        dismissals.dismiss(warning.identity)
        #expect(dismissals.dismissed.contains(warning.identity))

        let removed = Model(
            machines: [emptyMachine("nixos", reached: .reached)],
            inbox: [],
            flows: [],
            needs: [],
            subscriptions: [],
            launchWarnings: []
        )
        dismissals.reconcile(model: removed)
        #expect(dismissals.dismissed.isEmpty)
    }

    @Test func sameModelDetectsLaunchWarningChanges() {
        let base = Model(
            machines: [], inbox: [], flows: [], needs: [], subscriptions: [], launchWarnings: [])
        let warned = Model(
            machines: [],
            inbox: [],
            flows: [],
            needs: [],
            subscriptions: [],
            launchWarnings: [
                LaunchWarning(machine: "mac", pid: 42, number: 1, text: "mcp skipped")
            ]
        )
        #expect(sameModel(base, base))
        #expect(!sameModel(base, warned))
        #expect(sameModel(warned, warned))
    }
}
