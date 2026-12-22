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

    @Test func filteredWorkSpeaksSearchCountsAndZeroResults() {
        let issue1 = LunePhone.Issue(number: StubIssueNumber(1), title: "Dark mode", labels: [])
        let issue2 = LunePhone.Issue(number: StubIssueNumber(2), title: "Dark theme", labels: [])
        let pull1 = LunePhone.Pull(
            number: StubPullNumber(10), title: "Fix dark", draft: false, branch: "fix",
            author: nil, mergeability: .mergeable)
        let pull2 = LunePhone.Pull(
            number: StubPullNumber(11), title: "More dark", draft: true, branch: "more",
            author: nil, mergeability: .mergeable)

        let unfiltered = FilteredWork(
            issues: .open(issues: [issue1], more: false), pulls: [pull1], morePulls: false,
            mode: .unfiltered)
        #expect(unfiltered.searchSpoken == nil)

        let none = FilteredWork(
            issues: .open(issues: [], more: false), pulls: [], morePulls: false,
            mode: .filtered(query: "missing"))
        #expect(none.searchSpoken == Spoken("No results for missing"))

        let oneIssue = FilteredWork(
            issues: .open(issues: [issue1], more: false), pulls: [], morePulls: false,
            mode: .filtered(query: "dark"))
        #expect(oneIssue.searchSpoken == Spoken("1 issue matching dark"))

        let twoIssuesOnePull = FilteredWork(
            issues: .open(issues: [issue1, issue2], more: false), pulls: [pull1], morePulls: false,
            mode: .filtered(query: "dark"))
        #expect(twoIssuesOnePull.searchSpoken == Spoken("2 issues, 1 pull request matching dark"))

        let twoPullsOff = FilteredWork(
            issues: .off, pulls: [pull1, pull2], morePulls: false,
            mode: .filtered(query: "dark"))
        #expect(twoPullsOff.searchSpoken == Spoken("2 pull requests matching dark"))

        let zeroOff = FilteredWork(
            issues: .off, pulls: [], morePulls: false, mode: .filtered(query: "none"))
        #expect(zeroOff.searchSpoken == Spoken("No results for none"))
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

    @Test func aCancelledSendKeepsTheDraftAndTellsItsOutcome() async {
        let outbox = Outbox()
        let blank = await outbox.send { _ in }
        #expect(blank == .skipped)
        outbox.typed = "hello"

        let (entered, enter) = AsyncStream<Void>.makeStream()
        let task = Task {
            await outbox.send { _ in
                enter.yield()
                try await Task.sleep(for: .seconds(600))
            }
        }
        for await _ in entered { break }
        #expect(outbox.locked)
        task.cancel()
        let cancelled = await task.value

        #expect(cancelled == .cancelled)
        #expect(outbox.outgoing == .typing)
        #expect(outbox.typed == "hello")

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
