import Accessibility
import Foundation
import LunePhone
import Testing

@testable import Lune

@MainActor
struct ReachabilityAnnouncementsTests {
    @Test func activeSurfaceOwnershipTracksInactiveMountModeToggleAndSheetPresentation() {
        let bus = AnnouncementBus(deliver: { _ in })
        let inbox = UUID()
        let summary = UUID()
        let askSheet = UUID()

        bus.uncover(inbox)
        #expect(bus.isFrontmost(inbox))

        bus.setActive(false, surface: summary)
        #expect(bus.isFrontmost(inbox))
        #expect(!bus.isFrontmost(summary))

        bus.setActive(true, surface: summary)
        #expect(bus.isFrontmost(summary))
        #expect(!bus.isFrontmost(inbox))

        bus.uncover(askSheet)
        #expect(bus.isFrontmost(askSheet))
        #expect(!bus.isFrontmost(summary))

        bus.close(askSheet)
        #expect(bus.isFrontmost(summary))

        bus.setActive(false, surface: summary)
        #expect(!bus.isFrontmost(summary))
        #expect(bus.isFrontmost(inbox))

        bus.setActive(true, surface: summary)
        #expect(bus.isFrontmost(summary))

        bus.close(summary)
        #expect(!bus.isFrontmost(summary))
        #expect(bus.isFrontmost(inbox))
    }

    @Test func machineReachMapsWatchedReachHostAndStatus() {
        let watched = Reach(
            id: 1, host: "desktop",
            wire: .refused(why: Explained("timeout"), last: nil, since: nil))
        let mapped = MachineReach(watched)

        #expect(mapped.name == "desktop")
        #expect(mapped.via == "desktop")
        #expect(mapped.reached == .unreached(why: Explained("timeout"), since: nil))
    }

    @Test func watchedHostEditsStaySilentWhileDisconnectRetryAndRecoverySpeak() {
        var outages = MachineOutages([reach("desktop", .reached)])

        #expect(outages.heard([reach("desktop", .reached), reach("mac", .reaching)]).isEmpty)
        #expect(outages.heard([reach("desktop", .reached), reach("mac", .reached)]).isEmpty)
        #expect(outages.heard([reach("mac", .reached), reach("desktop", .reached)]).isEmpty)
        #expect(
            outages.heard([reach("mac", .reached), reach("desktop", offline)])
                == [Spoken("desktop is offline", .high)])
        #expect(outages.heard([reach("desktop", offline), reach("mac", .reached)]).isEmpty)
        #expect(outages.heard([reach("desktop", .reaching), reach("mac", .reached)]).isEmpty)
        #expect(
            outages.heard([reach("desktop", .reached), reach("mac", .reached)])
                == [Spoken("desktop is back online")])
        #expect(
            outages.heard([reach("desktop", .reached), reach("mac", offline)])
                == [Spoken("mac is offline", .high)])
        #expect(outages.heard([reach("desktop", .reached)]).isEmpty)
    }

    @Test func projectErrorsSpeakOnlyNewOrChangedUnkeptErrorsWhileFrontmost() {
        var delivered: [Spoken] = []
        let bus = AnnouncementBus(deliver: { delivered.append($0) })
        let tree = UUID()
        let project = UUID()
        bus.uncover(tree)
        bus.uncover(tree)
        #expect(bus.isFrontmost(tree))

        var tracker = MachineProjectErrors([MachineProjectError(name: "mac", error: "initial")])
        #expect(tracker.heard([MachineProjectError(name: "mac", error: " initial ")]).isEmpty)
        #expect(
            tracker.heard([MachineProjectError(name: "mac", error: "timeout")])
                == [Spoken("Error: Couldn’t load projects on mac: timeout", .high)])
        #expect(tracker.heard([MachineProjectError(name: "mac", error: "timeout")]).isEmpty)
        #expect(
            tracker.heard([MachineProjectError(name: "mac", error: "   ")])
                == [Spoken("Error: Couldn’t load projects on mac", .high)])
        #expect(tracker.heard([MachineProjectError(name: "mac", error: nil)]).isEmpty)

        bus.uncover(project)
        for spoken in tracker.heard([MachineProjectError(name: "mac", error: "hidden")])
        where bus.isFrontmost(tree) {
            bus.post(spoken)
        }
        #expect(delivered.isEmpty)

        bus.close(project)
        for spoken in tracker.heard([MachineProjectError(name: "mac", error: "visible")])
        where bus.isFrontmost(tree) {
            bus.post(spoken)
        }
        #expect(delivered == [Spoken("Error: Couldn’t load projects on mac: visible", .high)])
    }

    @Test func coveredSurfaceSuppressesTurnAnnouncementsUntilUncovered() {
        var delivered: [Spoken] = []
        let bus = AnnouncementBus(deliver: { delivered.append($0) })
        let chat = UUID()
        let briefSheet = UUID()
        var before = TurnAnnouncementKey(nil)
        var turn = AskTurn(words: "check", steps: [.said(text: "First")])

        bus.uncover(chat)
        for spoken in before.news(
            for: turn,
            isVisible: bus.isFrontmost(chat),
            voiceOverEnabled: true,
            switchControlEnabled: false
        ) {
            bus.post(spoken, on: chat)
        }
        #expect(delivered == [Spoken("First", .low)])
        #expect(bus.cue.spoken == Spoken("First", .low))
        before = TurnAnnouncementKey(turn)

        bus.uncover(briefSheet)
        turn.append(.said(text: "Hidden behind sheet"))
        let hiddenNews = before.news(
            for: turn,
            isVisible: bus.isFrontmost(chat),
            voiceOverEnabled: true,
            switchControlEnabled: false
        )
        #expect(hiddenNews.isEmpty)
        bus.post(Spoken("Hidden behind sheet", .low), on: chat)
        #expect(delivered == [Spoken("First", .low)])
        before = TurnAnnouncementKey(turn)

        bus.close(briefSheet)
        turn.append(.said(text: "After sheet"))
        for spoken in before.news(
            for: turn,
            isVisible: bus.isFrontmost(chat),
            voiceOverEnabled: true,
            switchControlEnabled: false
        ) {
            bus.post(spoken, on: chat)
        }
        #expect(delivered == [Spoken("First", .low), Spoken("After sheet", .low)])
        #expect(bus.cue.spoken == Spoken("After sheet", .low))
    }

    @Test func coveredReachabilityAndOfflineAlertsDoNotCancelSheetPending() async throws {
        var delivered: [Spoken] = []
        let sleeps = TestSleeps()
        let bus = AnnouncementBus(
            deliver: { delivered.append($0) }, sleep: { try await sleeps.wait(for: $0) })
        let background = UUID()
        let sheet = UUID()
        let sheetPending = Spoken("Loading brief…", .low)

        bus.uncover(background)
        bus.uncover(sheet)
        bus.post(sheetPending, settles: AnnouncementBus.busySettle, on: sheet)
        await Task.yield()

        let away = AwayMachine(
            name: "mac", via: "mac", status: .unreached(why: Explained("timeout"), since: nil))
        let reachability = try #require(
            AwayMachine.transition(from: nil, to: away, activeHost: "mac"))
        bus.post(reachability, on: background)
        var outages = MachineOutages([reach("mac", .reached)])
        for spoken in outages.heard([reach("mac", offline)]) {
            bus.post(spoken, on: background)
        }

        await sleeps.resumeAll()
        await Task.yield()
        #expect(delivered == [sheetPending])

        bus.close(sheet)
        for spoken in outages.heard([reach("mac", .reached)]) {
            bus.post(spoken, on: background)
        }
        #expect(delivered == [sheetPending, Spoken("mac is back online")])
    }

    private let offline = Reached.unreached(why: Explained("offline"), since: nil)

    private func reach(_ name: String, _ reached: Reached) -> MachineReach {
        MachineReach(name: name, via: name, reached: reached)
    }
}

@MainActor
struct LaunchWarningAnnouncementsTests {
    @Test func launchWarningSpokenFormatsTrimmedTextOrFallsBackWithDefaultPriority() {
        #expect(
            Spoken.launchWarning(on: " mac ", text: "  mcp failed \n")
                == Spoken("Launch warning on mac: mcp failed", .default))
        #expect(
            Spoken.launchWarning(on: "mac", text: "   \t\n ")
                == Spoken("Launch warning on mac", .default))
        #expect(
            Spoken.launchWarning(on: "nixos", text: "")
                == Spoken("Launch warning on nixos", .default))
    }

    @Test func launchWarningsSpeakOnlyUnseenMatchingUndismissedWarningsWhileFrontmost() {
        let initial = LaunchWarning(machine: "mac", pid: 10, number: 1, text: "initial warning")
        let macNew = LaunchWarning(machine: "mac", pid: 10, number: 2, text: "  mcp skipped ")
        let macRestarted = LaunchWarning(machine: "mac", pid: 11, number: 1, text: "restarted")
        let nixosHidden = LaunchWarning(machine: "nixos", pid: 20, number: 1, text: "env missing")
        let nixosVisible = LaunchWarning(machine: "nixos", pid: 20, number: 2, text: "   ")
        let covered = LaunchWarning(machine: "mac", pid: 11, number: 2, text: "while covered")
        let visible = LaunchWarning(machine: "mac", pid: 11, number: 3, text: "after close")

        var tracker = LaunchWarningTracker([initial])
        #expect(tracker.heard([initial]).isEmpty)
        #expect(
            tracker.heard([initial, macNew, macNew])
                == [Spoken("Launch warning on mac: mcp skipped")])
        #expect(tracker.heard([initial, macNew]).isEmpty)

        #expect(tracker.heard([initial, macNew, nixosHidden], only: "mac").isEmpty)
        #expect(tracker.heard([initial, macNew, nixosHidden], only: nil).isEmpty)
        #expect(
            tracker.heard([initial, macNew, nixosHidden, nixosVisible], only: "nixos")
                == [Spoken("Launch warning on nixos")])

        #expect(tracker.heard([nixosHidden, nixosVisible]).isEmpty)
        #expect(tracker.heard([initial, macNew, nixosHidden, nixosVisible]).isEmpty)
        #expect(
            tracker.heard([macRestarted, nixosHidden, nixosVisible])
                == [Spoken("Launch warning on mac: restarted")])

        var freshTracker = LaunchWarningTracker([])
        let dismissed: Set<LaunchWarningID> = [macNew.identity]
        #expect(freshTracker.heard([macNew], dismissed: dismissed).isEmpty)
        #expect(freshTracker.heard([macNew]).isEmpty)

        var delivered: [Spoken] = []
        let bus = AnnouncementBus(deliver: { delivered.append($0) })
        let inbox = UUID()
        let sheet = UUID()
        bus.uncover(inbox)
        #expect(bus.isFrontmost(inbox))

        bus.uncover(sheet)
        for spoken in tracker.heard([macRestarted, covered], dismissed: dismissed)
        where bus.isFrontmost(inbox) {
            bus.post(spoken, on: inbox)
        }
        #expect(delivered.isEmpty)

        bus.close(sheet)
        #expect(bus.isFrontmost(inbox))
        for spoken in tracker.heard([macRestarted, covered, visible], dismissed: dismissed)
        where bus.isFrontmost(inbox) {
            bus.post(spoken, on: inbox)
        }
        #expect(delivered == [Spoken("Launch warning on mac: after close")])
    }

    @Test func launchWarningTrackerIgnoresInvalidRecordsAndBoundsTrackedScopes() {
        let blankMachine = LaunchWarning(machine: "   ", pid: 10, number: 1, text: "ignored")
        let zeroPid = LaunchWarning(machine: "mac", pid: 0, number: 1, text: "ignored")
        let zeroNumber = LaunchWarning(machine: "mac", pid: 10, number: 0, text: "ignored")
        let valid = LaunchWarning(machine: "mac", pid: 10, number: 1, text: "real warning")

        var tracker = LaunchWarningTracker([blankMachine, zeroPid, zeroNumber])
        #expect(
            tracker.heard([blankMachine, zeroPid, zeroNumber, valid])
                == [Spoken("Launch warning on mac: real warning")])

        let fullBatch = (1...LaunchWarningTracker.scopesMax).map { index in
            LaunchWarning(
                machine: "host-\(index)",
                pid: 1,
                number: 1,
                text: "warning \(index)"
            )
        }
        let nextHost = LaunchWarning(
            machine: "host-next",
            pid: 1,
            number: 1,
            text: "warning next"
        )
        var bounded = LaunchWarningTracker(fullBatch)
        #expect(
            bounded.heard([nextHost]) == [Spoken("Launch warning on host-next: warning next")])
        #expect(bounded.heard([nextHost]).isEmpty)
    }

    @Test func borrowedLaunchWarningSurfaceDoesNotManageLifecycleOrCancelSheetPending()
        async throws
    {
        let inbox = UUID()
        let borrowed = AnnouncementSurface.borrowed(inbox)
        #expect(!borrowed.managesLifecycle)
        #expect(borrowed.resolved(fallback: UUID()) == inbox)

        var delivered: [Spoken] = []
        let sleeps = TestSleeps()
        let bus = AnnouncementBus(
            deliver: { delivered.append($0) },
            sleep: { try await sleeps.wait(for: $0) }
        )
        let sheet = UUID()
        let sheetPending = Spoken("Loading brief…", .low)

        bus.uncover(inbox)
        bus.uncover(sheet)
        bus.post(sheetPending, settles: AnnouncementBus.busySettle, on: sheet)
        await Task.yield()

        var tracker = LaunchWarningTracker([])
        let covered = LaunchWarning(machine: "mac", pid: 10, number: 1, text: "covered")
        for spoken in tracker.heard([covered]) {
            bus.post(spoken, on: inbox)
        }

        await sleeps.resumeAll()
        await Task.yield()
        #expect(delivered == [sheetPending])
    }
}
