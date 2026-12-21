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

    @Test func offlineMachinesSpeakOnlyNewOfflineOrRecoveredTransitions() {
        let offline = Reached.unreached(why: Explained("offline"), since: nil)
        let onlineMac = makeMachine("mac", reached: .reached)
        let onlineLinux = makeMachine("linux", reached: .reached)
        let offlineMac = makeMachine("mac", reached: offline)
        let offlineLinux = makeMachine("linux", reached: offline)

        #expect([offlineMac].offlineSpoken(since: [offlineMac]) == nil)
        #expect(
            [offlineMac, onlineLinux].offlineSpoken(since: [onlineMac, onlineLinux])
                == Spoken("mac is offline", .high))
        #expect(
            [offlineMac, offlineLinux].offlineSpoken(since: [onlineMac, onlineLinux])
                == Spoken("2 machines offline: mac, linux", .high))
        #expect(
            [onlineMac, onlineLinux].offlineSpoken(since: [offlineMac, onlineLinux])
                == Spoken("mac is back online"))
        #expect(
            [onlineMac, onlineLinux].offlineSpoken(since: [offlineMac, offlineLinux])
                == Spoken("2 machines back online: mac, linux"))
        #expect([onlineLinux].offlineSpoken(since: [offlineMac, onlineLinux]) == nil)
        #expect(
            [onlineMac, offlineLinux].offlineSpoken(since: [offlineMac, onlineLinux])
                == Spoken("linux is offline", .high))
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

    @Test func outboxEarlyCancellationAnnouncesCancelledAndPreservesDraft() async {
        var posted: [Spoken] = []
        let bus = AnnouncementBus(deliver: { posted.append($0) })
        let outbox = Outbox()
        outbox.typed = "hello"

        let (entered, enter) = AsyncStream<Void>.makeStream()
        let task = Task {
            await outbox.send(
                { _ in
                    enter.yield()
                    try await Task.sleep(for: .seconds(600))
                },
                announcements: bus
            )
        }
        for await _ in entered { break }
        #expect(outbox.locked)
        task.cancel()
        let cancelledOutcome = await task.value

        #expect(cancelledOutcome == .cancelled)
        #expect(outbox.outgoing == .typing)
        #expect(outbox.typed == "hello")
        #expect(posted == [Spoken.cancelled])

        let failedOutcome = await outbox.send(
            { _ in throw SendFailureError() }, announcements: bus)
        #expect(failedOutcome == .failed)
        #expect(posted == [Spoken.cancelled])

        let sentOutcome = await outbox.send({ _ in }, announcements: bus)
        #expect(sentOutcome == .sent)
        #expect(outbox.typed.isEmpty)
        #expect(posted == [Spoken.cancelled])
    }

    private func makeMachine(_ name: String, reached: Reached) -> Machine {
        Machine(
            name: name,
            at: At(via: name, on: nil),
            reached: reached,
            mainOrchestrator: nil,
            held: .untold,
            tally: Tally(waiting: 0, dots: 0, busy: 0)
        )
    }
}
