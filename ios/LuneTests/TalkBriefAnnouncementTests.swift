import Accessibility
import Foundation
import LunePhone
import Testing

@testable import Lune

@MainActor
struct TalkBriefAnnouncementTests {
    @Test func briefStatusSettledSpokenCoversAllCases() throws {
        let brief = try sampleBrief()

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
        let brief = try sampleBrief()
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

        await sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [Spoken("Brief ready")])
    }

    @Test func preparingBriefSettlesThenAnnouncesReady() async throws {
        let brief = try sampleBrief()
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

        await sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [Spoken("Preparing brief…", .low)])

        tracker.sync(ready, isActive: true, surface: surface, in: bus)
        #expect(posted == [Spoken("Preparing brief…", .low), Spoken("Brief ready")])
    }

    @Test func coveredTalkSurfaceSuppressesBriefStatusAnnouncements() async throws {
        let brief = try sampleBrief()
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
        await sleeps.resumeAll()
        await Task.yield()
        tracker.sync(ready, isActive: true, surface: talk, in: bus)
        tracker.sync(failed, isActive: true, surface: talk, in: bus)
        #expect(posted.isEmpty)

        bus.close(sheet)
        tracker.sync(ready, isActive: true, surface: talk, in: bus)
        #expect(posted == [Spoken("Brief ready")])
    }

    @Test func briefAnnouncementGateSuppressesUnchangedReadyAcrossDisconnectAndReconnect() throws {
        let first = try sampleBrief(session: "s1", text: "All quiet")
        let second = try sampleBrief(session: "s2", text: "One PR merged")
        var posted: [Spoken] = []
        let bus = AnnouncementBus(deliver: { posted.append($0) })
        let surface = UUID()
        let tracker = SettledAnnouncementTracker()
        var gate = BriefAnnouncementGate.live
        var status = BriefStatus.ready(first)

        bus.uncover(surface)
        #expect(gate.settledSpoken(for: status, isTalk: false, isReached: true) == nil)
        #expect(gate.settledSpoken(for: status, isTalk: true, isReached: false) == nil)

        tracker.sync(
            gate.settledSpoken(for: status, isTalk: true, isReached: true),
            isActive: true, surface: surface, in: bus)
        #expect(posted == [Spoken("Brief ready")])

        status = gate.disconnect(from: status)
        #expect(status == .ready(first))
        tracker.sync(
            gate.settledSpoken(for: status, isTalk: true, isReached: false),
            isActive: true, surface: surface, in: bus)
        tracker.sync(
            gate.settledSpoken(for: status, isTalk: true, isReached: true),
            isActive: true, surface: surface, in: bus)
        #expect(posted == [Spoken("Brief ready")])

        status = gate.applyLoaded(.ready(first))
        tracker.sync(
            gate.settledSpoken(for: status, isTalk: true, isReached: true),
            isActive: true, surface: surface, in: bus)
        #expect(posted == [Spoken("Brief ready")])

        status = gate.applyLoaded(.ready(second))
        tracker.sync(
            gate.settledSpoken(for: status, isTalk: true, isReached: true),
            isActive: true, surface: surface, in: bus)
        #expect(posted == [Spoken("Brief ready"), Spoken("Brief ready")])
    }

    @Test func briefAnnouncementGateSuppressesInterruptedBriefUntilReconnectLoadCompletes() throws {
        let brief = try sampleBrief()
        let interrupted: [BriefStatus] = [
            .loading(existing: brief, request: .fetch, machine: "mac"),
            .preparing(existing: brief),
            .failed(existing: brief, message: "timeout"),
        ]

        for initial in interrupted {
            var posted: [Spoken] = []
            let bus = AnnouncementBus(deliver: { posted.append($0) })
            let surface = UUID()
            let tracker = SettledAnnouncementTracker()
            var gate = BriefAnnouncementGate.live
            var status = initial

            bus.uncover(surface)
            status = gate.disconnect(from: status)
            #expect(status == .ready(brief))
            #expect(gate == .interruptedBeforeDisconnect)

            status = gate.disconnect(from: status)
            #expect(gate == .interruptedBeforeDisconnect)

            tracker.sync(
                gate.settledSpoken(for: status, isTalk: true, isReached: true),
                isActive: true, surface: surface, in: bus)
            #expect(posted.isEmpty)

            status = gate.applyLoaded(.ready(brief))
            #expect(gate == .live)
            tracker.sync(
                gate.settledSpoken(for: status, isTalk: true, isReached: true),
                isActive: true, surface: surface, in: bus)
            #expect(posted == [Spoken("Brief ready")])
        }

        var emptyGate = BriefAnnouncementGate.live
        #expect(
            emptyGate.disconnect(
                from: .loading(existing: nil, request: .fetch, machine: "mac")
            ) == .empty)
        #expect(emptyGate == .live)
    }

    private func sampleBrief(session: String = "s1", text: String = "All quiet") throws
        -> LoadedBrief
    {
        try #require(
            LoadedBrief(
                TalkBrief(
                    session: session, briefedAt: nil, brief: text, preparing: false, error: nil)
            ))
    }
}
