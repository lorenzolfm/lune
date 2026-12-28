import Accessibility
import Foundation
import LunePhone
import Testing

@testable import Lune

@MainActor
struct SettledAnnouncementTests {
    @Test func simultaneousActivationAndStatusSyncDoesNotCancelPendingAnnouncement() async {
        var posted: [Spoken] = []
        let sleeps = TestSleeps()
        let bus = AnnouncementBus(
            deliver: { posted.append($0) }, sleep: { try await sleeps.wait(for: $0) })
        let surface = UUID()
        let tracker = SettledAnnouncementTracker()
        let loading = AgentScreenStatus.loading.settledSpoken

        bus.uncover(surface)
        tracker.sync(loading, isActive: true, surface: surface, in: bus)
        tracker.sync(loading, isActive: true, surface: surface, in: bus)
        await Task.yield()
        #expect(posted.isEmpty)

        sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [loading.spoken])
    }

    @Test func coveringSurfaceBeforeSettleSuppressesEmissionWithoutMarkingSpoken() async {
        var posted: [Spoken] = []
        let sleeps = TestSleeps()
        let bus = AnnouncementBus(
            deliver: { posted.append($0) }, sleep: { try await sleeps.wait(for: $0) })
        let agent = UUID()
        let sheet = UUID()
        let tracker = SettledAnnouncementTracker()
        let loading = AgentScreenStatus.loading.settledSpoken

        bus.uncover(agent)
        tracker.sync(loading, isActive: true, surface: agent, in: bus)
        await Task.yield()
        bus.uncover(sheet)
        sleeps.resumeAll()
        await Task.yield()
        #expect(posted.isEmpty)

        bus.close(sheet)
        tracker.sync(loading, isActive: true, surface: agent, in: bus)
        await Task.yield()
        sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [loading.spoken])
    }

    @Test func resetBeforeSettleCancelsAndAllowsReannouncingOnReappear() async {
        var posted: [Spoken] = []
        let sleeps = TestSleeps()
        let bus = AnnouncementBus(
            deliver: { posted.append($0) }, sleep: { try await sleeps.wait(for: $0) })
        let surface = UUID()
        let tracker = SettledAnnouncementTracker()
        let loading = AgentScreenStatus.loading.settledSpoken

        bus.uncover(surface)
        tracker.sync(loading, isActive: true, surface: surface, in: bus)
        await Task.yield()
        tracker.reset(in: bus)
        sleeps.resumeAll()
        await Task.yield()
        #expect(posted.isEmpty)

        tracker.sync(loading, isActive: true, surface: surface, in: bus)
        await Task.yield()
        sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [loading.spoken])
    }

    @Test func changingPendingStatusFromDelayedToImmediateEmitsImmediately() async {
        var posted: [Spoken] = []
        let sleeps = TestSleeps()
        let bus = AnnouncementBus(
            deliver: { posted.append($0) }, sleep: { try await sleeps.wait(for: $0) })
        let surface = UUID()
        let tracker = SettledAnnouncementTracker()
        let spoken = Spoken("Status")

        bus.uncover(surface)
        tracker.sync(
            SettledSpoken(spoken, settles: AnnouncementBus.busySettle),
            isActive: true, surface: surface, in: bus)
        await Task.yield()
        tracker.sync(
            SettledSpoken(spoken, settles: .zero),
            isActive: true, surface: surface, in: bus)
        #expect(posted == [spoken])

        sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [spoken])
    }

    @Test func deliveredAnnouncementSuppressesDuplicatesUntilCleared() async {
        var posted: [Spoken] = []
        let sleeps = TestSleeps()
        let bus = AnnouncementBus(
            deliver: { posted.append($0) }, sleep: { try await sleeps.wait(for: $0) })
        let surface = UUID()
        let tracker = SettledAnnouncementTracker()
        let loading = AgentScreenStatus.loading.settledSpoken

        bus.uncover(surface)
        tracker.sync(loading, isActive: true, surface: surface, in: bus)
        await Task.yield()
        sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [loading.spoken])

        tracker.sync(loading, isActive: true, surface: surface, in: bus)
        #expect(posted == [loading.spoken])

        tracker.sync(nil, isActive: true, surface: surface, in: bus)
        tracker.sync(loading, isActive: true, surface: surface, in: bus)
        await Task.yield()
        sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [loading.spoken, loading.spoken])
    }

    @Test func coveredSurfacePostDoesNotCancelFrontmostPendingAnnouncement() async {
        var posted: [Spoken] = []
        let sleeps = TestSleeps()
        let bus = AnnouncementBus(
            deliver: { posted.append($0) }, sleep: { try await sleeps.wait(for: $0) })
        let front = UUID()
        let back = UUID()
        let frontSpoken = Spoken("Loading agent screen", .low)

        bus.uncover(back)
        bus.uncover(front)
        bus.post(frontSpoken, settles: AnnouncementBus.busySettle, on: front)
        await Task.yield()
        bus.post(Spoken("Hidden error", .high), on: back)
        sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [frontSpoken])
    }

    @Test func overnightCoordinatorTracksHiddenReasonChangesAndCoveredSurface() async {
        let coordinator = OvernightQueueCoordinator()
        let fetcher = ImmediateOvernightFetcher()
        var posted: [Spoken] = []
        let bus = AnnouncementBus(deliver: { posted.append($0) })
        let flows = UUID()
        let sheet = UUID()
        let err1 = Unanswered.Refused(why: Explained("timeout"))
        let err2 = Unanswered.Refused(why: Explained("disk full"))
        let err3 = Unanswered.Refused(why: Explained("refused"))

        bus.uncover(flows)
        coordinator.surface = flows
        coordinator.isVisible = true

        fetcher.nextResult = .failure(err1)
        await coordinator.load(on: "nixos", in: fetcher, announcements: bus)
        #expect(
            posted == [Spoken("Error: Couldn’t load overnight queue on nixos: timeout", .high)])

        coordinator.isVisible = false
        fetcher.nextResult = .failure(err2)
        await coordinator.load(on: "nixos", in: fetcher, announcements: bus)
        #expect(coordinator.errors["nixos"] == "disk full")
        #expect(posted.count == 1)

        coordinator.isVisible = true
        fetcher.nextResult = .failure(err1)
        await coordinator.load(on: "nixos", in: fetcher, announcements: bus)
        #expect(posted.count == 2)
        #expect(
            posted.last == Spoken("Error: Couldn’t load overnight queue on nixos: timeout", .high))

        bus.uncover(sheet)
        fetcher.nextResult = .failure(err3)
        await coordinator.load(on: "nixos", in: fetcher, announcements: bus)
        #expect(coordinator.errors["nixos"] == "refused")
        #expect(posted.count == 2)

        bus.close(sheet)
        fetcher.nextResult = .failure(err3)
        await coordinator.load(on: "nixos", in: fetcher, announcements: bus)
        #expect(posted.count == 3)
        #expect(
            posted.last == Spoken("Error: Couldn’t load overnight queue on nixos: refused", .high))
    }

    @Test func briefStatusSettledSpokenCoversAllCases() throws {
        let brief = try #require(
            LoadedBrief(
                TalkBrief(
                    session: "s1", briefedAt: nil, brief: "All quiet", preparing: false, error: nil)
            ))

        #expect(BriefStatus.empty.settledSpoken == nil)
        #expect(
            BriefStatus.loading(existing: nil, request: .fetch, machine: "mac").settledSpoken
                == SettledSpoken(
                    Spoken("Loading brief…", .low), settles: AnnouncementBus.busySettle))
        #expect(
            BriefStatus.preparing(existing: brief).settledSpoken
                == SettledSpoken(
                    Spoken("Preparing brief…", .low), settles: AnnouncementBus.busySettle))
        #expect(BriefStatus.ready(brief).settledSpoken == SettledSpoken(Spoken("Brief ready")))
        #expect(
            BriefStatus.failed(existing: brief, message: "connection lost").settledSpoken
                == SettledSpoken(Spoken.error("connection lost")))
    }

    @Test func fastBriefLoadCancelsPendingLoadingAnnouncement() async throws {
        let brief = try #require(
            LoadedBrief(
                TalkBrief(
                    session: "s1", briefedAt: nil, brief: "All quiet", preparing: false, error: nil)
            ))
        var posted: [Spoken] = []
        let sleeps = TestSleeps()
        let bus = AnnouncementBus(
            deliver: { posted.append($0) }, sleep: { try await sleeps.wait(for: $0) })
        let surface = UUID()
        let tracker = SettledAnnouncementTracker()
        let loading =
            BriefStatus.loading(existing: nil, request: .fetch, machine: "mac").settledSpoken
        let ready = BriefStatus.ready(brief).settledSpoken

        bus.uncover(surface)
        tracker.sync(loading, isActive: true, surface: surface, in: bus)
        await Task.yield()
        #expect(posted.isEmpty)

        tracker.cancelIfChanged(ready, in: bus)
        tracker.sync(ready, isActive: true, surface: surface, in: bus)
        #expect(posted == [Spoken("Brief ready")])

        sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [Spoken("Brief ready")])
    }

    @Test func preparingBriefSettlesThenAnnouncesReady() async throws {
        let brief = try #require(
            LoadedBrief(
                TalkBrief(
                    session: "s1", briefedAt: nil, brief: "All quiet", preparing: false, error: nil)
            ))
        var posted: [Spoken] = []
        let sleeps = TestSleeps()
        let bus = AnnouncementBus(
            deliver: { posted.append($0) }, sleep: { try await sleeps.wait(for: $0) })
        let surface = UUID()
        let tracker = SettledAnnouncementTracker()
        let preparing = BriefStatus.preparing(existing: nil).settledSpoken
        let ready = BriefStatus.ready(brief).settledSpoken

        bus.uncover(surface)
        tracker.sync(preparing, isActive: true, surface: surface, in: bus)
        await Task.yield()
        #expect(posted.isEmpty)

        sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [Spoken("Preparing brief…", .low)])

        tracker.sync(ready, isActive: true, surface: surface, in: bus)
        #expect(posted == [Spoken("Preparing brief…", .low), Spoken("Brief ready")])
    }

    @Test func coveredTalkSurfaceSuppressesBriefStatusAnnouncements() async throws {
        let brief = try #require(
            LoadedBrief(
                TalkBrief(
                    session: "s1", briefedAt: nil, brief: "All quiet", preparing: false, error: nil)
            ))
        var posted: [Spoken] = []
        let sleeps = TestSleeps()
        let bus = AnnouncementBus(
            deliver: { posted.append($0) }, sleep: { try await sleeps.wait(for: $0) })
        let talk = UUID()
        let sheet = UUID()
        let tracker = SettledAnnouncementTracker()
        let preparing = BriefStatus.preparing(existing: nil).settledSpoken
        let ready = BriefStatus.ready(brief).settledSpoken
        let failed = BriefStatus.failed(existing: brief, message: "timeout").settledSpoken

        bus.uncover(talk)
        bus.uncover(sheet)
        tracker.sync(preparing, isActive: true, surface: talk, in: bus)
        await Task.yield()
        sleeps.resumeAll()
        await Task.yield()
        tracker.sync(ready, isActive: true, surface: talk, in: bus)
        tracker.sync(failed, isActive: true, surface: talk, in: bus)
        #expect(posted.isEmpty)

        bus.close(sheet)
        tracker.sync(ready, isActive: true, surface: talk, in: bus)
        #expect(posted == [Spoken("Brief ready")])
    }
}

@MainActor
private final class ImmediateOvernightFetcher: OvernightQueueFetching {
    var nextResult: Result<OvernightQueue?, Error> = .success(nil)

    func overnightQueue(on _: String) async throws -> OvernightQueue? {
        try nextResult.get()
    }
}

@MainActor
private final class TestSleeps {
    private typealias Waiter = CheckedContinuation<Void, Error>

    private struct Entry {
        let id: UInt64
        let continuation: Waiter
    }

    private var entries: [Entry] = []
    private var nextID: UInt64 = 0

    func wait(for _: Duration) async throws {
        try Task.checkCancellation()
        nextID &+= 1
        let id = nextID
        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { (continuation: Waiter) in
                if Task.isCancelled {
                    continuation.resume(throwing: CancellationError())
                } else {
                    entries.append(Entry(id: id, continuation: continuation))
                }
            }
        } onCancel: {
            Task { @MainActor in
                self.cancel(id: id)
            }
        }
    }

    func resumeAll() {
        let pending = entries
        entries.removeAll()
        for entry in pending {
            entry.continuation.resume()
        }
    }

    private func cancel(id: UInt64) {
        guard let index = entries.firstIndex(where: { $0.id == id }) else { return }
        entries.remove(at: index).continuation.resume(throwing: CancellationError())
    }
}
