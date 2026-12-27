import Foundation
import LunePhone
import Testing

@testable import Lune

private struct OfflineSendError: Error {}

@MainActor
struct MachineReachabilityTests {
    private func reach(_ name: String, via: String? = nil, reached: Reached = .reached)
        -> MachineReach
    {
        MachineReach(name: name, via: via ?? name, reached: reached)
    }

    private var offline: Reached {
        .unreached(why: Explained("offline"), since: nil)
    }

    private var offlineAway: AwayReach {
        .unreached(why: Explained("offline"), since: nil)
    }

    @Test func defaultHostSelectsFirstOnlineOrFallsBackToFirstConfigured() {
        #expect(MachineReachability.defaultHost(in: []) == nil)

        let allOnline = [reach("mac"), reach("linux")]
        #expect(MachineReachability.defaultHost(in: allOnline) == "mac")

        let firstOffline = [reach("mac", reached: offline), reach("linux", reached: .reached)]
        #expect(MachineReachability.defaultHost(in: firstOffline) == "linux")

        let firstReaching = [
            reach("mac", reached: .reaching),
            reach("linux", reached: .reached),
        ]
        #expect(MachineReachability.defaultHost(in: firstReaching) == "linux")

        let allOffline = [
            reach("mac", reached: offline),
            reach("linux", reached: .reaching),
        ]
        #expect(MachineReachability.defaultHost(in: allOffline) == "mac")
    }

    @Test func preferredHostHonorsSelectionThenOnlineFallbackThenOnlineThenOfflineFallback() {
        let mixed = [
            reach("mac", reached: offline),
            reach("linux", reached: .reached),
            reach("workstation", reached: .reached),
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
            reach("mac", reached: offline),
            reach("linux", reached: .reaching),
        ]
        #expect(
            MachineReachability.preferredHost(in: allOffline, selected: nil, fallback: "linux")
                == "linux"
        )
        #expect(
            MachineReachability.preferredHost(in: allOffline, selected: nil, fallback: "missing")
                == "mac"
        )
        #expect(
            MachineReachability.preferredHost(in: allOffline, selected: nil, fallback: nil)
                == "mac"
        )
        #expect(
            MachineReachability.preferredHost(in: allOffline, selected: "linux", fallback: "mac")
                == "linux"
        )
    }

    @Test func latchedTalkHostStaysPinnedAcrossReachabilityFlipsUntilRemoved() {
        let initial = [
            reach("mac", reached: offline),
            reach("linux", reached: .reached),
        ]
        let latched = MachineReachability.preferredHost(
            in: initial, selected: nil, fallback: "mac")
        #expect(latched == "linux")

        let macCameOnline = [
            reach("mac", reached: .reached),
            reach("linux", reached: .reached),
        ]
        #expect(
            MachineReachability.preferredHost(
                in: macCameOnline, selected: latched, fallback: "mac")
                == "linux"
        )

        let linuxWentOffline = [
            reach("mac", reached: .reached),
            reach("linux", reached: offline),
        ]
        #expect(
            MachineReachability.preferredHost(
                in: linuxWentOffline, selected: latched, fallback: "mac")
                == "linux"
        )

        let linuxRemoved = [reach("mac", reached: .reached)]
        #expect(
            MachineReachability.preferredHost(
                in: linuxRemoved, selected: latched, fallback: "mac")
                == "mac"
        )
    }

    @Test func alternateOnlineHostFindsAnotherReachedMachine() {
        let mixed = [
            reach("mac", reached: offline),
            reach("linux", reached: .reached),
            reach("workstation", reached: .reached),
        ]

        #expect(MachineReachability.alternateOnlineHost(in: mixed, excluding: "mac") == "linux")
        #expect(
            MachineReachability.alternateOnlineHost(in: mixed, excluding: "linux")
                == "workstation"
        )

        let onlyCurrentOnline = [
            reach("mac", reached: .reached),
            reach("linux", reached: offline),
        ]
        #expect(
            MachineReachability.alternateOnlineHost(in: onlyCurrentOnline, excluding: "mac") == nil
        )

        let allOffline = [
            reach("mac", reached: offline),
            reach("linux", reached: .reaching),
        ]
        #expect(MachineReachability.alternateOnlineHost(in: allOffline, excluding: "mac") == nil)
    }

    @Test func awayReachRepresentsOnlyNonReachedStatesWithMatchingIndicators() {
        #expect(reach("mac", reached: .reached).away == nil)

        let reaching = reach("mac", via: "hub", reached: .reaching).away
        #expect(reaching == AwayMachine(name: "mac", via: "hub", status: .reaching))
        #expect(reaching?.status.indicatorSymbol == "arrow.clockwise")
        #expect(reaching?.status.accessibilityStatus == "reaching")

        let unreached = reach("mac", via: "hub", reached: offline).away
        #expect(unreached == AwayMachine(name: "mac", via: "hub", status: offlineAway))
        #expect(unreached?.status.indicatorSymbol == "wifi.exclamationmark")
        #expect(unreached?.status.accessibilityStatus == "offline")
    }

    @Test func selectorAccessibilityValueOmitsSuffixWhenReachedAndAnnouncesAwayStates() {
        #expect(
            MachineReachability.selectorAccessibilityValue(
                prefix: "Claude",
                host: "localhost",
                away: nil
            ) == "Claude, localhost"
        )
        #expect(
            MachineReachability.selectorAccessibilityValue(
                prefix: "Claude",
                host: "mac",
                away: .reaching
            ) == "Claude, mac, reaching"
        )
        #expect(
            MachineReachability.selectorAccessibilityValue(
                prefix: "Claude",
                host: "mac",
                away: offlineAway
            ) == "Claude, mac, offline"
        )
        #expect(
            MachineReachability.selectorAccessibilityValue(host: "mac", away: nil)
                == "mac"
        )
        #expect(
            MachineReachability.selectorAccessibilityValue(host: "mac", away: .reaching)
                == "mac, reaching"
        )
        #expect(
            MachineReachability.selectorAccessibilityValue(host: "mac", away: offlineAway)
                == "mac, offline"
        )
    }

    @Test func outboxTypedPreservesUnsentDraftAcrossFailedCancelledAndFollowUpStates() async {
        let outbox = Outbox()
        outbox.typed = "draft message"
        #expect(outbox.typed == "draft message")

        await outbox.send { _ in throw OfflineSendError() }
        #expect(outbox.typed == "draft message")

        let (entered, enter) = AsyncStream<Void>.makeStream()
        let inFlight = Task {
            await outbox.send { _ in
                enter.yield()
                try? await Task.sleep(for: .seconds(600))
                throw OfflineSendError()
            }
        }
        for await _ in entered { break }
        #expect(outbox.locked)
        #expect(outbox.typed == "draft message")
        inFlight.cancel()
        let outcome = await inFlight.value
        #expect(outcome == .cancelled)
        #expect(outbox.typed == "draft message")

        await outbox.send { _ in }
        #expect(outbox.typed.isEmpty)

        outbox.typed = "follow-up while sent"
        #expect(outbox.typed == "follow-up while sent")
    }
}

extension MachineReachabilityTests {
    @Test func indexedModelAndLunedLookupMachineReachability() async throws {
        let machines = [
            emptyMachine("mac", reached: .reached),
            emptyMachine("linux", reached: offline),
            emptyMachine("box", reached: .reaching),
            emptyMachine("linux", reached: .reached),
        ]
        let model = Model(
            machines: machines, inbox: [], flows: [], needs: [], subscriptions: [])
        let indexed = IndexedModel(model)

        #expect(indexed.reached("mac") == .reached)
        #expect(indexed.reached("linux") == offline)
        #expect(indexed.reached("box") == .reaching)
        #expect(indexed.reached("unknown") == nil)

        try await withLuned(watching: "mac", machines: machines) { luned in
            #expect(luned.isMachineReached("mac"))
            #expect(!luned.isMachineReached("linux"))
            #expect(!luned.isMachineReached("box"))
            #expect(!luned.isMachineReached("unknown"))
            #expect(luned.blockedReason(on: "mac") == nil)
            #expect(luned.blockedReason(on: "linux")?.contains("linux is offline") == true)
            #expect(luned.blockedReason(on: "box")?.contains("reaching box") == true)
            #expect(luned.blockedReason(on: "unknown")?.contains("no longer shows") == true)

            luned.remove("mac")
            #expect(!luned.isMachineReached("mac"))
        }
    }

    @Test func canMutateRequiresReachedAndNotBusy() {
        #expect(MachineReachability.canMutate(reached: true))
        #expect(MachineReachability.canMutate(reached: true, busy: false))
        #expect(!MachineReachability.canMutate(reached: true, busy: true))
        #expect(!MachineReachability.canMutate(reached: false))
        #expect(!MachineReachability.canMutate(reached: false, busy: false))
        #expect(!MachineReachability.canMutate(reached: false, busy: true))
    }

    @Test func staleFootersCoverFlowsProjectAndInbox() {
        #expect(
            MachineReachability.flowsStaleFooter(hasStaleFlows: false, hasStaleOvernight: false)
                == nil)
        #expect(
            MachineReachability.flowsStaleFooter(hasStaleFlows: true, hasStaleOvernight: false)
                == "Flows from offline machines may be out of date until they reconnect.")
        #expect(
            MachineReachability.flowsStaleFooter(hasStaleFlows: false, hasStaleOvernight: true)
                == "Overnight queues from offline machines may be out of date until they reconnect."
        )
        #expect(
            MachineReachability.flowsStaleFooter(hasStaleFlows: true, hasStaleOvernight: true)
                == "Flows and overnight queues from offline machines may be out of date until they reconnect."
        )

        #expect(MachineReachability.projectStaleFooter(hasCachedContent: false) == nil)
        #expect(
            MachineReachability.projectStaleFooter(hasCachedContent: true)
                == "Worktrees and views shown here may be out of date until this machine reconnects."
        )

        #expect(
            MachineReachability.inboxStaleFooter(hasStaleNeeds: false, hasStaleAgents: false)
                == nil)
        #expect(
            MachineReachability.inboxStaleFooter(hasStaleNeeds: true, hasStaleAgents: false)
                == "Needs from offline machines may be out of date until they reconnect.")
        #expect(
            MachineReachability.inboxStaleFooter(hasStaleNeeds: false, hasStaleAgents: true)
                == "Agents from offline machines may be out of date until they reconnect.")
        #expect(
            MachineReachability.inboxStaleFooter(hasStaleNeeds: true, hasStaleAgents: true)
                == "Needs and agents from offline machines may be out of date until they reconnect."
        )

        #expect(MachineReachability.treeStaleFooter(hasCachedContent: false) == nil)
        #expect(
            MachineReachability.treeStaleFooter(hasCachedContent: true)
                == "Projects and counts shown here may be out of date until this machine reconnects."
        )
    }

    @Test func treeCachedContentDetectsOrchestratorOrNonEmptyProjects() {
        #expect(!emptyMachine("mac", reached: offline).hasTreeCachedContent)

        let unkept = Machine(
            name: "mac", at: At(via: "mac", on: nil), reached: offline,
            mainOrchestrator: nil, held: .unkept(why: "denied"),
            tally: Tally(waiting: 0, dots: 0, busy: 0))
        #expect(!unkept.hasTreeCachedContent)

        let untold = Machine(
            name: "mac", at: At(via: "mac", on: nil), reached: offline,
            mainOrchestrator: nil, held: .untold,
            tally: Tally(waiting: 0, dots: 0, busy: 0))
        #expect(!untold.hasTreeCachedContent)

        let withProject = sampleMachine(
            name: "mac", projects: [sampleProject(id: 1, name: "lune", worktrees: [])])
        #expect(withProject.hasTreeCachedContent)

        let withOrchestrator = sampleMachine(
            name: "mac",
            projects: [],
            mainOrchestrator: samplePinnedOrchestrator(view: sampleView(id: 1, found: .untold)))
        #expect(withOrchestrator.hasTreeCachedContent)
    }

    @Test func listingRetryIsReadyOnlyWhenTheRelayCanAnswerIt() {
        func status(_ reached: Reached, directReach: Reached?) -> RetryStatus {
            MachineReachability.listingRetry(
                reached: reached, directReach: directReach, retrying: false)
        }

        #expect(status(.reached, directReach: .reached) == .ready)
        #expect(status(offline, directReach: offline) == .ready)
        #expect(status(offline, directReach: .reached) == .blocked)
        #expect(status(offline, directReach: .reaching) == .blocked)
        #expect(status(offline, directReach: nil) == .blocked)
        #expect(status(.reaching, directReach: .reaching) == .blocked)
        #expect(status(.reaching, directReach: .reached) == .blocked)
    }

    @Test func aListingRetryInFlightShowsWhateverTheReach() {
        for reached in [Reached.reached, .reaching, offline] {
            #expect(
                MachineReachability.listingRetry(
                    reached: reached, directReach: reached, retrying: true) == .retrying)
        }
    }
}
