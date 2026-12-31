import Accessibility
import Foundation
import LunePhone
import SwiftUI
import Testing

@testable import Lune

@MainActor
struct OvernightQueueRetryTests {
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

    @Test func manualRetryCancelsFastBusySpeechAndSpeaksRecoveryWithHaptics() async throws {
        let coordinator = OvernightQueueCoordinator()
        let fetcher = FakeOvernightQueueFetcher()
        let sleeps = TestSleeps()
        var posted: [Spoken] = []
        var sensory: [SensoryFeedback] = []
        let bus = AnnouncementBus(
            deliver: { posted.append($0) },
            sleep: { try await sleeps.wait(for: $0) }
        )
        let surface = UUID()
        let err = Unanswered.Refused(why: Explained("timeout"))
        let recovered = queue([.queued])

        bus.uncover(surface)
        coordinator.surface = surface
        coordinator.isVisible = true
        await loadSingle(coordinator, fetcher: fetcher, announcements: bus, result: .failure(err))
        posted.removeAll()

        let task = try #require(
            coordinator.retry(
                on: "nixos",
                reached: true,
                in: fetcher,
                announcements: bus,
                onSensory: { sensory.append($0) }
            )
        )
        #expect(sensory == [.impact(weight: .light)])
        await waitUntil { fetcher.pendingCount(for: "nixos") == 1 }
        await Task.yield()
        #expect(posted.isEmpty)

        fetcher.resume("nixos", with: .success(recovered))
        await task.value
        sleeps.resumeAll()
        await Task.yield()

        #expect(posted == [.loadedOvernightQueue(on: "nixos")])
        #expect(sensory == [.impact(weight: .light), .success])
        #expect(coordinator.errors["nixos"] == nil)
        #expect(coordinator.queues["nixos"] == recovered)
    }

    @Test func manualRetrySpeaksSettledBusyProgressOnSlowLoadAndRecovers() async throws {
        let coordinator = OvernightQueueCoordinator()
        let fetcher = FakeOvernightQueueFetcher()
        let sleeps = TestSleeps()
        var posted: [Spoken] = []
        var sensory: [SensoryFeedback] = []
        let bus = AnnouncementBus(
            deliver: { posted.append($0) },
            sleep: { try await sleeps.wait(for: $0) }
        )
        let surface = UUID()
        let err = Unanswered.Refused(why: Explained("timeout"))

        bus.uncover(surface)
        coordinator.surface = surface
        coordinator.isVisible = true
        await loadSingle(coordinator, fetcher: fetcher, announcements: bus, result: .failure(err))
        posted.removeAll()

        let task = try #require(
            coordinator.retry(
                on: "nixos",
                reached: true,
                in: fetcher,
                announcements: bus,
                onSensory: { sensory.append($0) }
            )
        )
        await waitUntil { fetcher.pendingCount(for: "nixos") == 1 }
        await Task.yield()
        sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [Spoken("Retrying overnight queue on nixos…", .low)])

        fetcher.resume("nixos", with: .success(nil))
        await task.value

        #expect(
            posted == [
                .retryingOvernightQueue(on: "nixos"),
                .loadedOvernightQueue(on: "nixos"),
            ])
        #expect(sensory == [.impact(weight: .light), .success])
        #expect(coordinator.errors["nixos"] == nil)
    }

    @Test func manualRetrySpeaksRepeatFailureAndFiresErrorHaptic() async throws {
        let coordinator = OvernightQueueCoordinator()
        let fetcher = FakeOvernightQueueFetcher()
        var posted: [Spoken] = []
        var sensory: [SensoryFeedback] = []
        let bus = AnnouncementBus(deliver: { posted.append($0) })
        let surface = UUID()
        let err = Unanswered.Refused(why: Explained("timeout"))
        let expected = Spoken("Error: Couldn’t load overnight queue on nixos: timeout", .high)

        bus.uncover(surface)
        coordinator.surface = surface
        coordinator.isVisible = true
        await loadSingle(coordinator, fetcher: fetcher, announcements: bus, result: .failure(err))
        await loadSingle(coordinator, fetcher: fetcher, announcements: bus, result: .failure(err))
        #expect(posted == [expected])

        let task = try #require(
            coordinator.retry(
                on: "nixos",
                reached: true,
                in: fetcher,
                announcements: bus,
                onSensory: { sensory.append($0) }
            )
        )
        await waitUntil { fetcher.pendingCount(for: "nixos") == 1 }
        fetcher.resume("nixos", with: .failure(err))
        await task.value

        #expect(posted == [expected, expected])
        #expect(sensory == [.impact(weight: .light), .error])

        await loadSingle(coordinator, fetcher: fetcher, announcements: bus, result: .failure(err))
        #expect(posted == [expected, expected])
    }

    @Test func blockedManualRetryIsANoOp() async {
        let coordinator = OvernightQueueCoordinator()
        let fetcher = FakeOvernightQueueFetcher()
        var posted: [Spoken] = []
        var sensory: [SensoryFeedback] = []
        let bus = AnnouncementBus(deliver: { posted.append($0) })

        coordinator.isVisible = true
        let offline = coordinator.retry(
            on: "nixos",
            reached: false,
            in: fetcher,
            announcements: bus,
            onSensory: { sensory.append($0) }
        )
        #expect(offline == nil)
        #expect(sensory.isEmpty)
        #expect(posted.isEmpty)
        #expect(fetcher.callCount(for: "nixos") == 0)

        let inFlight = Task {
            await coordinator.loadAll(
                on: ["nixos"], keeping: ["nixos"], in: fetcher, announcements: bus)
        }
        await waitUntil {
            fetcher.pendingCount(for: "nixos") == 1 && coordinator.loading == ["nixos"]
        }

        let whileLoading = coordinator.retry(
            on: "nixos",
            reached: true,
            in: fetcher,
            announcements: bus,
            onSensory: { sensory.append($0) }
        )
        #expect(whileLoading == nil)
        #expect(sensory.isEmpty)
        #expect(posted.isEmpty)

        fetcher.resume("nixos", with: .success(nil))
        await inFlight.value
    }
}

extension OvernightQueueRetryTests {
    @Test func manualRetrySuppressesSpeechWhenHiddenOrCovered() async throws {
        let coordinator = OvernightQueueCoordinator()
        let fetcher = FakeOvernightQueueFetcher()
        var posted: [Spoken] = []
        var sensory: [SensoryFeedback] = []
        let bus = AnnouncementBus(deliver: { posted.append($0) })
        let flows = UUID()
        let sheet = UUID()
        let err = Unanswered.Refused(why: Explained("timeout"))

        bus.uncover(flows)
        coordinator.surface = flows
        coordinator.isVisible = false

        let hidden = try #require(
            coordinator.retry(
                on: "nixos",
                reached: true,
                in: fetcher,
                announcements: bus,
                onSensory: { sensory.append($0) }
            )
        )
        await waitUntil { fetcher.pendingCount(for: "nixos") == 1 }
        fetcher.resume("nixos", with: .failure(err))
        await hidden.value
        #expect(posted.isEmpty)
        #expect(sensory == [.impact(weight: .light), .error])

        sensory.removeAll()
        coordinator.isVisible = true
        bus.uncover(sheet)
        let covered = try #require(
            coordinator.retry(
                on: "nixos",
                reached: true,
                in: fetcher,
                announcements: bus,
                onSensory: { sensory.append($0) }
            )
        )
        await waitUntil { fetcher.pendingCount(for: "nixos") == 1 }
        fetcher.resume("nixos", with: .success(nil))
        await covered.value
        #expect(posted.isEmpty)
        #expect(sensory == [.impact(weight: .light), .success])
    }

    @Test func cancelledManualRetryCancelsBusySpeechAndSkipsOutcomeHaptic() async throws {
        let coordinator = OvernightQueueCoordinator()
        let fetcher = FakeOvernightQueueFetcher()
        let sleeps = TestSleeps()
        var posted: [Spoken] = []
        var sensory: [SensoryFeedback] = []
        let bus = AnnouncementBus(
            deliver: { posted.append($0) },
            sleep: { try await sleeps.wait(for: $0) }
        )
        let surface = UUID()

        bus.uncover(surface)
        coordinator.surface = surface
        coordinator.isVisible = true

        let cancelled = try #require(
            coordinator.retry(
                on: "nixos",
                reached: true,
                in: fetcher,
                announcements: bus,
                onSensory: { sensory.append($0) }
            )
        )
        await waitUntil { fetcher.pendingCount(for: "nixos") == 1 }
        await Task.yield()
        cancelled.cancel()
        fetcher.resume("nixos", with: .success(nil))
        await cancelled.value
        sleeps.resumeAll()
        await Task.yield()

        #expect(posted.isEmpty)
        #expect(sensory == [.impact(weight: .light)])
    }

    @Test func aRetrySupersededByAFailedChangeReportsTheReload() async throws {
        try await withLuned(
            watching: "other", machines: [emptyMachine("nixos", reached: .reached)]
        ) { luned in
            let coordinator = OvernightQueueCoordinator()
            let fetcher = FakeOvernightQueueFetcher()
            var posted: [Spoken] = []
            var sensory: [SensoryFeedback] = []
            var failures: [String] = []
            let bus = AnnouncementBus(deliver: { posted.append($0) })
            let err = Unanswered.Refused(why: Explained("timeout"))
            let order = try #require(queue([.queued]).orders.first)

            coordinator.isVisible = true
            await loadSingle(
                coordinator, fetcher: fetcher, announcements: bus, result: .failure(err))
            posted.removeAll()

            let task = try #require(
                coordinator.retry(
                    on: "nixos", reached: true, in: fetcher, announcements: bus,
                    onSensory: { sensory.append($0) }))
            await waitUntil { fetcher.pendingCount(for: "nixos") == 1 }
            coordinator.remove(
                order,
                on: "nixos",
                in: luned,
                feedback: FlowControlFeedback(
                    announcements: bus,
                    onSensory: { _ in },
                    onFailure: { failures.append($0) }
                )
            )
            for _ in 0..<500 where !coordinator.busyOrders.isEmpty {
                try await Task.sleep(for: .milliseconds(10))
            }
            #expect(coordinator.busyOrders.isEmpty)
            #expect(failures.count == 1)

            fetcher.resume("nixos", with: .success(nil))
            await waitUntil { fetcher.pendingCount(for: "nixos") == 1 }
            #expect(sensory == [.impact(weight: .light)])

            fetcher.resume("nixos", with: .failure(err))
            await task.value
            #expect(
                posted.last
                    == Spoken("Error: Couldn’t load overnight queue on nixos: timeout", .high))
            #expect(sensory == [.impact(weight: .light), .error])
            #expect(fetcher.callCount(for: "nixos") == 3)
        }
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
