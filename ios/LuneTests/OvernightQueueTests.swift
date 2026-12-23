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
