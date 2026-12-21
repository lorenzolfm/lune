import Foundation
import LunePhone
import Testing

@testable import Lune

private struct OfflineSendError: Error {}

@MainActor
struct MachineReachabilityTests {
    private func machine(_ name: String, reached: Reached = .reached) -> Machine {
        Machine(
            name: name,
            at: At(via: name, on: nil),
            reached: reached,
            mainOrchestrator: nil,
            held: .kept(projects: []),
            tally: Tally(waiting: 0, dots: 0, busy: 0)
        )
    }

    private var offline: Reached {
        .unreached(why: Explained("offline"), since: nil)
    }

    @Test func defaultHostSelectsFirstOnlineOrFallsBackToFirstConfigured() {
        #expect(MachineReachability.defaultHost(in: []) == nil)

        let allOnline = [machine("mac"), machine("linux")]
        #expect(MachineReachability.defaultHost(in: allOnline) == "mac")

        let firstOffline = [machine("mac", reached: offline), machine("linux", reached: .reached)]
        #expect(MachineReachability.defaultHost(in: firstOffline) == "linux")

        let firstReaching = [
            machine("mac", reached: .reaching),
            machine("linux", reached: .reached),
        ]
        #expect(MachineReachability.defaultHost(in: firstReaching) == "linux")

        let allOffline = [
            machine("mac", reached: offline),
            machine("linux", reached: .reaching),
        ]
        #expect(MachineReachability.defaultHost(in: allOffline) == "mac")
    }

    @Test func preferredHostHonorsExplicitSelectionThenReachedFallbackThenDefault() {
        let mixed = [
            machine("mac", reached: offline),
            machine("linux", reached: .reached),
            machine("workstation", reached: .reached),
        ]

        #expect(
            MachineReachability.preferredHost(in: mixed, selected: "mac", fallback: "linux")
                == "mac"
        )
        #expect(
            MachineReachability.preferredHost(
                in: mixed, selected: "missing", fallback: "workstation"
            ) == "workstation"
        )
        #expect(
            MachineReachability.preferredHost(in: mixed, selected: nil, fallback: "workstation")
                == "workstation"
        )
        #expect(
            MachineReachability.preferredHost(in: mixed, selected: nil, fallback: "mac")
                == "linux"
        )
        #expect(
            MachineReachability.preferredHost(in: mixed, selected: nil, fallback: nil)
                == "linux"
        )

        let allOffline = [
            machine("mac", reached: offline),
            machine("linux", reached: .reaching),
        ]
        #expect(
            MachineReachability.preferredHost(in: allOffline, selected: nil, fallback: "linux")
                == "mac"
        )
        #expect(
            MachineReachability.preferredHost(in: allOffline, selected: "linux", fallback: "mac")
                == "linux"
        )
    }

    @Test func alternateOnlineHostFindsAnotherReachedMachine() {
        let mixed = [
            machine("mac", reached: offline),
            machine("linux", reached: .reached),
            machine("workstation", reached: .reached),
        ]

        #expect(MachineReachability.alternateOnlineHost(in: mixed, excluding: "mac") == "linux")
        #expect(
            MachineReachability.alternateOnlineHost(in: mixed, excluding: "linux")
                == "workstation"
        )

        let onlyCurrentOnline = [
            machine("mac", reached: .reached),
            machine("linux", reached: offline),
        ]
        #expect(
            MachineReachability.alternateOnlineHost(in: onlyCurrentOnline, excluding: "mac") == nil
        )

        let allOffline = [
            machine("mac", reached: offline),
            machine("linux", reached: .reaching),
        ]
        #expect(MachineReachability.alternateOnlineHost(in: allOffline, excluding: "mac") == nil)
    }

    @Test func selectorAccessibilityValueOmitsSuffixWhenReachedAndAnnouncesOfflineStates() {
        #expect(
            MachineReachability.selectorAccessibilityValue(
                prefix: "Claude",
                host: "localhost",
                reached: .reached
            ) == "Claude, localhost"
        )
        #expect(
            MachineReachability.selectorAccessibilityValue(
                prefix: "Claude",
                host: "localhost",
                reached: nil
            ) == "Claude, localhost"
        )
        #expect(
            MachineReachability.selectorAccessibilityValue(
                prefix: "Claude",
                host: "mac",
                reached: .reaching
            ) == "Claude, mac, reaching"
        )
        #expect(
            MachineReachability.selectorAccessibilityValue(
                prefix: "Claude",
                host: "mac",
                reached: offline
            ) == "Claude, mac, offline"
        )
        #expect(
            MachineReachability.selectorAccessibilityValue(host: "mac", reached: .reached)
                == "mac"
        )
        #expect(
            MachineReachability.selectorAccessibilityValue(host: "mac", reached: .reaching)
                == "mac, reaching"
        )
        #expect(
            MachineReachability.selectorAccessibilityValue(host: "mac", reached: offline)
                == "mac, offline"
        )
    }

    @Test func outboxUnsentDraftPreservesTypingAndFailedDrafts() async {
        let outbox = Outbox()
        outbox.typed = "draft message"
        #expect(outbox.unsentDraft == "draft message")

        await outbox.send { _ in throw OfflineSendError() }
        #expect(outbox.unsentDraft == "draft message")

        await outbox.send { _ in }
        #expect(outbox.unsentDraft.isEmpty)
    }
}
