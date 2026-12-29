import Accessibility
import Foundation
import LunePhone
import Testing

@testable import Lune

private struct SendFailureError: Error {}

private nonisolated final class StubIssueNumber: IssueNumber, @unchecked Sendable {
    private let value: UInt32

    init(_ value: UInt32) {
        self.value = value
        super.init(noHandle: .init())
    }

    required init(unsafeFromHandle handle: UInt64) {
        self.value = 0
        super.init(unsafeFromHandle: handle)
    }

    override func raw() -> UInt32 { value }

    override func label() -> String { "#\(value)" }
}

private nonisolated final class StubPullNumber: PullNumber, @unchecked Sendable {
    private let value: UInt32

    init(_ value: UInt32) {
        self.value = value
        super.init(noHandle: .init())
    }

    required init(unsafeFromHandle handle: UInt64) {
        self.value = 0
        super.init(unsafeFromHandle: handle)
    }

    override func raw() -> UInt32 { value }

    override func label() -> String { "!\(value)" }
}

@MainActor
struct SurfaceAnnouncementsTests {
    @Test func awayMachineSpeaksReachabilityTransitionsAndSuppressesDuplicates() {
        let reaching = AwayMachine(name: "mac", via: "mac", status: .reaching)
        let offline = AwayMachine(
            name: "mac", via: "mac", status: .unreached(why: Explained("timeout"), since: nil))
        let offlineLater = AwayMachine(
            name: "mac", via: "mac",
            status: .unreached(why: Explained("timeout"), since: Date(timeIntervalSince1970: 99)))
        let offlineBlank = AwayMachine(
            name: "mac", via: "mac", status: .unreached(why: Explained("   "), since: nil))
        let linuxOffline = AwayMachine(
            name: "linux", via: "linux", status: .unreached(why: Explained("down"), since: nil))

        #expect(reaching.spoken == Spoken("Reaching mac…"))
        #expect(offline.spoken == Spoken("mac is offline: timeout", .high))
        #expect(offlineBlank.spoken == Spoken("mac is offline", .high))

        #expect(
            AwayMachine.transition(from: nil, to: reaching, activeHost: "mac")
                == Spoken("Reaching mac…"))
        #expect(
            AwayMachine.transition(from: reaching, to: offline, activeHost: "mac")
                == Spoken("mac is offline: timeout", .high))
        #expect(AwayMachine.transition(from: offline, to: offlineLater, activeHost: "mac") == nil)
        #expect(
            AwayMachine.transition(from: offline, to: nil, activeHost: "mac")
                == Spoken("mac is back online"))
        #expect(AwayMachine.transition(from: offline, to: nil, activeHost: "linux") == nil)
        #expect(
            AwayMachine.transition(from: offline, to: linuxOffline, activeHost: "linux")
                == Spoken("linux is offline: down", .high))
    }

    @Test func outagesSpeakOnlyNewlyOfflineAndRecoveredMachines() {
        let mac = Spoken("mac is offline", .high)
        var outages = MachineOutages([reach("mac", offline), reach("linux", .reached)])

        #expect(outages.heard([reach("mac", offline), reach("linux", .reached)]).isEmpty)
        #expect(
            outages.heard([reach("mac", .reached), reach("linux", offline)])
                == [Spoken("linux is offline", .high), Spoken("mac is back online")])
        #expect(outages.heard([reach("mac", offline), reach("linux", offline)]) == [mac])
        #expect(
            outages.heard([reach("mac", .reached), reach("linux", .reached)])
                == [Spoken("2 machines back online: mac, linux")])
        #expect(
            outages.heard([reach("mac", offline), reach("linux", offline)])
                == [Spoken("2 machines offline: mac, linux", .high)])
        #expect(outages.heard([reach("linux", offline)]).isEmpty)
        #expect(outages.heard([reach("mac", .reached), reach("linux", offline)]).isEmpty)
    }

    @Test func filteredOutagesTrackHiddenMachinesWithoutFalseAlerts() {
        let macOffline = [reach("mac", offline), reach("linux", .reached)]
        let bothOffline = [reach("mac", offline), reach("linux", offline)]
        let bothOnline = [reach("mac", .reached), reach("linux", .reached)]
        let linuxOffline = [reach("mac", .reached), reach("linux", offline)]
        var outages = MachineOutages(macOffline)

        #expect(outages.heard(macOffline, only: "linux").isEmpty)
        #expect(outages.heard(macOffline, only: nil).isEmpty)
        #expect(outages.heard(macOffline, only: "mac").isEmpty)

        #expect(outages.heard(bothOffline, only: "mac").isEmpty)
        #expect(outages.heard(bothOffline, only: nil).isEmpty)
        #expect(outages.heard(macOffline, only: nil) == [Spoken("linux is back online")])

        #expect(outages.heard(bothOnline, only: "linux").isEmpty)
        #expect(outages.heard(linuxOffline, only: "linux") == [Spoken("linux is offline", .high)])
        #expect(outages.heard(bothOnline, only: "linux") == [Spoken("linux is back online")])
    }

    @Test func aRetriedMachineSpeaksWhetherItCameBack() {
        var outages = MachineOutages([reach("mac", .reaching)])
        #expect(outages.heard([reach("mac", .reached)]).isEmpty)

        #expect(outages.heard([reach("mac", offline)]) == [Spoken("mac is offline", .high)])
        #expect(outages.heard([reach("mac", .reaching)]).isEmpty)
        #expect(outages.heard([reach("mac", offline)]) == [Spoken("mac is offline", .high)])
        #expect(outages.heard([reach("mac", .reaching)]).isEmpty)
        #expect(outages.heard([reach("mac", .reached)]) == [Spoken("mac is back online")])
    }

    @Test func onlyTheFrontmostSurfaceSpeaks() {
        let bus = AnnouncementBus(deliver: { _ in })
        let tab = UUID()
        let sheet = UUID()

        #expect(!bus.isFrontmost(tab))
        bus.uncover(tab)
        #expect(bus.isFrontmost(tab))
        bus.uncover(sheet)
        #expect(bus.isFrontmost(sheet))
        #expect(!bus.isFrontmost(tab))
        bus.close(sheet)
        #expect(bus.isFrontmost(tab))
        bus.uncover(tab)
        bus.close(tab)
        #expect(!bus.isFrontmost(tab))
    }

    @Test func treeViewAndProjectViewHandoffSuppressesDuplicateOfflineAlerts() {
        var delivered: [Spoken] = []
        let bus = AnnouncementBus(deliver: { delivered.append($0) })
        let treeSurface = UUID()
        let projectSurface = UUID()
        let macOffline = Spoken("mac is offline", .high)
        let macOnline = Spoken("mac is back online")
        var treeOutages = MachineOutages([reach("mac", .reached), reach("linux", .reached)])

        bus.uncover(treeSurface)
        #expect(bus.isFrontmost(treeSurface))

        for spoken in treeOutages.heard([reach("mac", offline), reach("linux", .reached)])
        where bus.isFrontmost(treeSurface) {
            bus.post(spoken)
        }
        #expect(delivered == [macOffline])

        var projectOutages = MachineOutages([reach("mac", offline)])
        bus.uncover(projectSurface)
        #expect(bus.isFrontmost(projectSurface))
        #expect(!bus.isFrontmost(treeSurface))

        for spoken in treeOutages.heard([reach("mac", .reached), reach("linux", .reached)])
        where bus.isFrontmost(treeSurface) {
            bus.post(spoken)
        }
        for spoken in projectOutages.heard([reach("mac", .reached)])
        where bus.isFrontmost(projectSurface) {
            bus.post(spoken)
        }
        #expect(delivered == [macOffline, macOnline])

        bus.close(projectSurface)
        #expect(bus.isFrontmost(treeSurface))

        for spoken in treeOutages.heard([reach("mac", offline), reach("linux", .reached)])
        where bus.isFrontmost(treeSurface) {
            bus.post(spoken)
        }
        #expect(delivered == [macOffline, macOnline, macOffline])
    }

    @Test func worktreeHeaderMenuAccessibilityLabelIncludesTrimmedNameOrFallsBack() {
        #expect(
            WorktreeHeader.menuAccessibilityLabel(for: "feature-login")
                == "Worktree actions for feature-login")
        #expect(
            WorktreeHeader.menuAccessibilityLabel(for: "  fix-ci \n")
                == "Worktree actions for fix-ci")
        #expect(WorktreeHeader.menuAccessibilityLabel(for: "") == "Worktree actions")
        #expect(WorktreeHeader.menuAccessibilityLabel(for: "   \t\n ") == "Worktree actions")
    }

    @Test func filteredWorkSpeaksSearchCountsAndZeroResults() throws {
        let issue1 = LunePhone.Issue(number: StubIssueNumber(1), title: "Dark mode", labels: [])
        let issue2 = LunePhone.Issue(number: StubIssueNumber(2), title: "Dark theme", labels: [])
        let pull1 = LunePhone.Pull(
            number: StubPullNumber(10), title: "Fix dark", draft: false, branch: "fix",
            author: nil, mergeability: .mergeable)
        let pull2 = LunePhone.Pull(
            number: StubPullNumber(11), title: "More dark", draft: true, branch: "more",
            author: nil, mergeability: .mergeable)

        func spoken(_ query: String, issues: Issues, pulls: [LunePhone.Pull]) throws -> Spoken? {
            let listing = Listing(
                .work(issues: issues, pulls: pulls, morePulls: false), keeping: nil)
            return try #require(listing.filtered(by: query)).searchSpoken
        }
        let oneOpen = Issues.open(issues: [issue1], more: false)
        let twoOpen = Issues.open(issues: [issue1, issue2], more: false)

        #expect(try spoken("", issues: oneOpen, pulls: [pull1]) == nil)
        #expect(
            try spoken("missing", issues: oneOpen, pulls: [pull1])
                == Spoken("No results for missing"))
        #expect(
            try spoken("dark", issues: oneOpen, pulls: []) == Spoken("1 issue matching dark"))
        #expect(
            try spoken("dark", issues: twoOpen, pulls: [pull1])
                == Spoken("2 issues, 1 pull request matching dark"))
        #expect(
            try spoken("dark", issues: .off, pulls: [pull1, pull2])
                == Spoken("2 pull requests matching dark"))
        #expect(
            try spoken("none", issues: .off, pulls: []) == Spoken("No results for none"))
    }

    @Test func machineEditsSpeakAddedRemovedAndReorderedWords() throws {
        let single = try #require(MachineRemoval(removing: ["desktop"], from: ["desktop", "mac"]))
        let multiple = try #require(
            MachineRemoval(removing: ["desktop", "mac"], from: ["desktop", "mac", "linux"]))

        #expect(Spoken.addedMachine("desktop") == Spoken("Added desktop"))
        #expect(Spoken.removedMachines(single) == Spoken("Removed desktop"))
        #expect(Spoken.removedMachines(multiple) == Spoken("Removed 2 machines: desktop, mac"))
        #expect(
            Spoken.movedMachine("mac", to: 1, of: 3) == Spoken("Moved mac to position 1 of 3"))
        #expect(
            Spoken.reorderedMachines(
                from: ["a", "b"], to: ["a", "b"], moved: IndexSet(integer: 0))
                == nil)
        #expect(
            Spoken.reorderedMachines(
                from: ["a", "b", "c"], to: ["b", "a", "c"], moved: IndexSet(integer: 1))
                == Spoken("Moved b to position 1 of 3"))
        #expect(
            Spoken.reorderedMachines(
                from: ["a", "b", "c"], to: ["c", "a", "b"], moved: IndexSet([0, 1]))
                == Spoken("Reordered 2 machines"))
    }

    @Test func outgoingMapsStatusToSpokenPriority() {
        #expect(Outgoing.typing.spoken == nil)
        #expect(Outgoing.sending(words: "hi").spoken == Spoken("Sending", .low))
        #expect(Outgoing.sent(words: "hi").spoken == Spoken("Sent"))
        #expect(
            Outgoing.failed(words: "hi", why: "offline").spoken
                == Spoken("Not sent: offline", .high))
    }

    @Test func aSendTellsItsOutcome() async {
        let outbox = Outbox()
        let blank = await outbox.send { _ in }
        #expect(blank == .skipped)
        outbox.typed = "hello"

        let failed = await outbox.send { _ in throw SendFailureError() }
        #expect(failed == .failed)

        let sent = await outbox.send { _ in }
        #expect(sent == .sent)
        #expect(outbox.typed.isEmpty)
    }

    private let offline = Reached.unreached(why: Explained("offline"), since: nil)

    private func reach(_ name: String, _ reached: Reached) -> MachineReach {
        MachineReach(name: name, via: name, reached: reached)
    }
}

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
        turn.steps.append(.said(text: "Hidden behind sheet"))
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
        turn.steps.append(.said(text: "After sheet"))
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

        sleeps.resumeAll()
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
