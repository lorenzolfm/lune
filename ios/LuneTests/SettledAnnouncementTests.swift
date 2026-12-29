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

    @Test func offlineAndReachabilityAlertsCancelPendingSettledAnnouncements() async throws {
        var posted: [Spoken] = []
        let sleeps = TestSleeps()
        let bus = AnnouncementBus(
            deliver: { posted.append($0) }, sleep: { try await sleeps.wait(for: $0) })
        let surface = UUID()
        let tracker = SettledAnnouncementTracker()
        let loading = SettledSpoken(
            Spoken("Loading issues and pull requests", .low), settles: AnnouncementBus.busySettle)

        bus.uncover(surface)
        tracker.sync(loading, isActive: true, surface: surface, in: bus)
        await Task.yield()
        #expect(posted.isEmpty)

        let offlineAway = AwayMachine(
            name: "mac", via: "mac", status: .unreached(why: Explained("timeout"), since: nil))
        let reachabilityAlert = try #require(
            AwayMachine.transition(from: nil, to: offlineAway, activeHost: "mac"))
        bus.post(reachabilityAlert, on: surface)
        sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [reachabilityAlert])
        #expect(bus.cue.spoken == reachabilityAlert)

        let search = SettledSpoken(
            Spoken("2 issues matching dark"), settles: AnnouncementBus.searchSettle)
        tracker.sync(search, isActive: true, surface: surface, in: bus)
        await Task.yield()

        let offline = Reached.unreached(why: Explained("offline"), since: nil)
        var outages = MachineOutages([
            MachineReach(name: "mac", via: "mac", reached: offline),
            MachineReach(name: "linux", via: "linux", reached: .reached),
        ])
        let pairedNews = outages.heard([
            MachineReach(name: "mac", via: "mac", reached: .reached),
            MachineReach(name: "linux", via: "linux", reached: offline),
        ])
        for spoken in pairedNews {
            bus.post(spoken, on: surface)
        }
        sleeps.resumeAll()
        await Task.yield()

        let linuxOffline = Spoken("linux is offline", .high)
        let macOnline = Spoken("mac is back online")
        #expect(posted == [reachabilityAlert, linuxOffline, macOnline])
        #expect(bus.cue.spoken == macOnline)
    }

    @Test func coveredSurfaceSuppressesScrollbackAndStatusUntilUncovered() async throws {
        var posted: [Spoken] = []
        let sleeps = TestSleeps()
        let bus = AnnouncementBus(
            deliver: { posted.append($0) }, sleep: { try await sleeps.wait(for: $0) })
        let terminal = UUID()
        let sheet = UUID()
        let scrollbackTracker = SettledAnnouncementTracker()
        let statusTracker = SettledAnnouncementTracker()
        let scrolled = try #require(
            Scrollback(back: 10, total: 100).spoken(since: Scrollback(back: 0, total: 100)))
        let scrollbackNotice = SettledSpoken(scrolled, settles: Duration.milliseconds(400))
        let closedStatus = SettledSpoken(Spoken("The terminal closed"))

        bus.uncover(terminal)
        scrollbackTracker.sync(scrollbackNotice, isActive: true, surface: terminal, in: bus)
        await Task.yield()

        bus.uncover(sheet)
        statusTracker.sync(closedStatus, isActive: true, surface: terminal, in: bus)
        sleeps.resumeAll()
        await Task.yield()
        #expect(posted.isEmpty)

        bus.close(sheet)
        scrollbackTracker.sync(scrollbackNotice, isActive: true, surface: terminal, in: bus)
        await Task.yield()
        sleeps.resumeAll()
        await Task.yield()
        statusTracker.sync(closedStatus, isActive: true, surface: terminal, in: bus)
        #expect(posted == [scrolled, closedStatus.spoken])
    }

    @Test func announcementSurfaceSeparatesOwnedAndBorrowedLifecycles() {
        let fallback = UUID()
        let shared = UUID()

        let standalone = AnnouncementSurface.owned()
        #expect(standalone.managesLifecycle)
        #expect(standalone.resolved(fallback: fallback) == fallback)

        let owned = AnnouncementSurface.owned(shared)
        #expect(owned.managesLifecycle)
        #expect(owned.resolved(fallback: fallback) == shared)

        let borrowed = AnnouncementSurface.borrowed(shared)
        #expect(!borrowed.managesLifecycle)
        #expect(borrowed.resolved(fallback: fallback) == shared)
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
final class TestSleeps {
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
