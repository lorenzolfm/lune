import Accessibility
import LunePhone
import Testing

@testable import Lune

@MainActor
struct AnnouncementsTests {
    @Test func aTurnSpeaksOnlyWhatArrivedSinceItWasLastHeard() {
        var turn = AskTurn(words: "why", steps: [.said(text: "Looking")])
        let heard = turn
        #expect(turn.spoken(since: nil) == [Spoken("Looking", .low)])
        #expect(turn.spoken(since: heard).isEmpty)

        turn.steps += [.ran(id: "1", command: "ls"), .denied(id: "2")]
        #expect(
            turn.spoken(since: heard)
                == [Spoken("Ran ls", .low), .error("A command was denied")])

        let stepped = turn
        turn.stopped = .failed("out of reach")
        #expect(turn.spoken(since: stepped) == [.error("out of reach")])
        #expect(turn.spoken(since: turn).isEmpty)
    }

    @Test func aNewTurnSpeaksAllItsStepsWhateverTheOneBeforeItHeld() {
        let before = AskTurn(
            words: "one", steps: [.said(text: "a"), .said(text: "b")], stopped: .cancelled)
        let now = AskTurn(words: "two", steps: [.said(text: "c")], stopped: .cancelled)

        #expect(now.spoken(since: before) == [Spoken("c", .low), Spoken("Cancelled")])
    }

    @Test func stepsAreSpokenShortPlainAndOnOneLine() {
        #expect(Step.said(text: " \n ").spoken == nil)
        #expect(
            Step.said(text: "See **this**\n\n[page](https://example.com)").spoken
                == Spoken("See this page", .low))
        #expect(
            Step.ran(id: "1", command: "cat <<E\n  a\nE").spoken == Spoken("Ran cat <<E a E", .low))

        let exact = String(repeating: "x", count: 200)
        #expect(Step.said(text: exact).spoken == Spoken(exact, .low))
        #expect(Step.said(text: exact + "y").spoken == Spoken(exact + "…", .low))
        #expect(
            Step.ran(id: "1", command: exact + "y").spoken == Spoken("Ran " + exact + "…", .low))
    }

    @Test func turnAnnouncementKeyTracksIdentityStepCountAndStopState() {
        let empty = TurnAnnouncementKey(nil)
        var turn = AskTurn(words: "why", steps: [.said(text: "First")])
        let first = TurnAnnouncementKey(turn)
        let sameTurn = turn

        #expect(first != empty)
        #expect(first == TurnAnnouncementKey(sameTurn))
        #expect(turn.spoken(since: empty) == [Spoken("First", .low)])
        #expect(turn.spoken(since: first).isEmpty)

        turn.steps.append(.ran(id: "1", command: "ls"))
        let stepped = TurnAnnouncementKey(turn)
        #expect(stepped != first)
        #expect(turn.spoken(since: first) == [Spoken("Ran ls", .low)])

        turn.stopped = .failed("offline")
        let stopped = TurnAnnouncementKey(turn)
        #expect(stopped != stepped)
        #expect(turn.spoken(since: stepped) == [.error("offline")])
        #expect(turn.spoken(since: stopped).isEmpty)

        let nextTurn = AskTurn(words: "next", steps: [.said(text: "Fresh")])
        #expect(TurnAnnouncementKey(nextTurn) != stopped)
        #expect(nextTurn.spoken(since: stopped) == [Spoken("Fresh", .low)])
    }

    @Test func turnAnnouncementGatesOnAssistiveTechAndSpeaksOnlyNewStepsWhenEnabledMidTurn() {
        var before = TurnAnnouncementKey(nil)
        var turn = AskTurn(words: "why", steps: [.said(text: "First")])

        #expect(
            before.news(
                for: turn,
                isVisible: true,
                voiceOverEnabled: false,
                switchControlEnabled: false
            ).isEmpty)
        before = TurnAnnouncementKey(turn)

        turn.steps.append(.said(text: "Second"))
        #expect(
            before.news(
                for: turn,
                isVisible: true,
                voiceOverEnabled: false,
                switchControlEnabled: false
            ).isEmpty)
        before = TurnAnnouncementKey(turn)

        turn.steps.append(.said(text: "Third"))
        #expect(
            before.news(
                for: turn,
                isVisible: false,
                voiceOverEnabled: true,
                switchControlEnabled: true
            ).isEmpty)
        #expect(
            before.news(
                for: turn,
                isVisible: true,
                voiceOverEnabled: true,
                switchControlEnabled: false
            ) == [Spoken("Third", .low)])
        before = TurnAnnouncementKey(turn)

        turn.stopped = .cancelled
        #expect(
            before.news(
                for: turn,
                isVisible: true,
                voiceOverEnabled: false,
                switchControlEnabled: true
            ) == [Spoken("Cancelled")])
        #expect(
            before.news(
                for: nil,
                isVisible: true,
                voiceOverEnabled: true,
                switchControlEnabled: true
            ).isEmpty)
    }

    @Test func largeAndBoundaryPayloadsProduceBounded200CharacterSpokenOutput() {
        let largeSaid =
            "   \nSee **this** [page](https://example.com) "
            + String(repeating: "a", count: 100_000)
        let expectedSaid = "See this page " + String(repeating: "a", count: 186) + "…"
        #expect(Step.said(text: largeSaid).spoken == Spoken(expectedSaid, .low))

        let largeRan = "  echo   " + String(repeating: "b", count: 100_000)
        let expectedRan = "Ran echo " + String(repeating: "b", count: 195) + "…"
        #expect(Step.ran(id: "1", command: largeRan).spoken == Spoken(expectedRan, .low))

        let exact = String(repeating: "x", count: 200)
        #expect(Step.said(text: exact + "   \n ").spoken == Spoken(exact, .low))
        #expect(Step.ran(id: "1", command: exact + "   \n ").spoken == Spoken("Ran " + exact, .low))

        let oneShort = String(repeating: "x", count: 199)
        #expect(Step.said(text: oneShort + "   more").spoken == Spoken(oneShort + " …", .low))

        let padded = String(repeating: " ", count: 2048) + "**ready**"
        #expect(Step.said(text: padded).spoken == Spoken("ready", .low))

        let longLink =
            "See [link](https://example.com/" + String(repeating: "z", count: 2000) + ")"
        let spokenLink = Step.said(text: longLink).spoken
        #expect(spokenLink?.priority == .low)
        #expect(spokenLink?.text.count == 201)
        #expect(spokenLink?.text.hasSuffix("…") == true)
    }

    @Test func scrollingSpeaksButOutputArrivingBelowAHeldViewDoesNot() {
        let live = Scrollback(back: 0, total: 100)
        let scrolled = Scrollback(back: 10, total: 100)

        #expect(live.spoken(since: Scrollback(back: 0, total: 90)) == nil)
        #expect(scrolled.spoken(since: live) == Spoken("10 of 100 lines back"))
        #expect(
            Scrollback(back: 10, total: 110).spoken(since: live)
                == Spoken("10 of 110 lines back"))
        #expect(Scrollback(back: 15, total: 105).spoken(since: scrolled) == nil)
        #expect(
            Scrollback(back: 5, total: 100).spoken(since: scrolled)
                == Spoken("5 of 100 lines back"))
        #expect(live.spoken(since: scrolled) == Spoken("Returned to live view"))
    }
}

@MainActor
struct AnnouncementBusTests {
    @Test func busAdvancesSequenceSoIdenticalCompletionsAreNotDropped() {
        var posted: [Spoken] = []
        let bus = AnnouncementBus(deliver: { posted.append($0) })

        bus.post(Spoken.markedNeedDone)
        let first = bus.cue
        bus.post(Spoken.markedNeedDone)
        let second = bus.cue

        #expect(first != second)
        #expect(first.sequence == 1)
        #expect(second.sequence == 2)
        #expect(first.spoken == Spoken.markedNeedDone)
        #expect(second.spoken == Spoken.markedNeedDone)
        #expect(posted == [Spoken.markedNeedDone, Spoken.markedNeedDone])
    }

    @Test func busSpeaksSettledBusyUpdateWhenSlowAndCancelsItWhenCompletedFast() async {
        var posted: [Spoken] = []
        let sleeps = PendingSleeps()
        let bus = AnnouncementBus(
            deliver: { posted.append($0) },
            sleep: { try await sleeps.wait(for: $0) }
        )

        bus.post(Spoken.markingNeedDone, settles: AnnouncementBus.busySettle)
        await Task.yield()
        #expect(sleeps.durations == [AnnouncementBus.busySettle])
        #expect(posted.isEmpty)

        sleeps.resumeNext()
        await Task.yield()
        #expect(posted == [Spoken.markingNeedDone])

        bus.post(Spoken.closingView("shell"), settles: AnnouncementBus.busySettle)
        await Task.yield()
        bus.post(Spoken.closedView("shell"))
        await Task.yield()
        #expect(posted == [Spoken.markingNeedDone, Spoken.closedView("shell")])

        bus.post(Spoken.closingWorktree("feat"), settles: AnnouncementBus.busySettle)
        await Task.yield()
        bus.cancelPending()
        await Task.yield()
        #expect(posted == [Spoken.markingNeedDone, Spoken.closedView("shell")])
    }

    @Test func busScopedCancelDoesNotCancelNewerPendingAnnouncement() async {
        var posted: [Spoken] = []
        let sleeps = PendingSleeps()
        let bus = AnnouncementBus(
            deliver: { posted.append($0) },
            sleep: { try await sleeps.wait(for: $0) }
        )

        let immediate = bus.post(Spoken.markedNeedDone)
        let first = bus.post(Spoken.closingView("shell"), settles: AnnouncementBus.busySettle)
        await Task.yield()
        let second = bus.post(Spoken.closingWorktree("feat"), settles: AnnouncementBus.busySettle)
        await Task.yield()
        #expect(second != first)

        bus.cancel(immediate)
        bus.cancel(first)
        sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [Spoken.markedNeedDone, Spoken.closingWorktree("feat")])

        let third = bus.post(Spoken.markingNeedDone, settles: AnnouncementBus.busySettle)
        await Task.yield()
        bus.cancel(third)
        await Task.yield()
        #expect(posted == [Spoken.markedNeedDone, Spoken.closingWorktree("feat")])
    }

    @Test func flowControlsSpeakBusyAndCompletedWords() {
        #expect(FlowControl.advance.busySpoken(worktree: "feat") == Spoken("Advancing feat…", .low))
        #expect(FlowControl.advance.completedSpoken(worktree: "feat") == Spoken("Advanced feat"))
        #expect(
            FlowControl.autoRest.busySpoken(worktree: "feat") == Spoken("Automating feat…", .low))
        #expect(
            FlowControl.autoRest.completedSpoken(worktree: "feat")
                == Spoken("Automating the rest of feat"))
        #expect(FlowControl.pause.busySpoken(worktree: "feat") == Spoken("Pausing feat…", .low))
        #expect(FlowControl.pause.completedSpoken(worktree: "feat") == Spoken("Paused feat"))
        #expect(FlowControl.resume.busySpoken(worktree: "feat") == Spoken("Resuming feat…", .low))
        #expect(FlowControl.resume.completedSpoken(worktree: "feat") == Spoken("Resumed feat"))
        #expect(
            FlowControl.resume.completedSpoken(worktree: "feat", harness: .codex)
                == Spoken("Resumed feat with Codex"))
        #expect(
            FlowControl.retryStep.busySpoken(worktree: "feat")
                == Spoken("Retrying step on feat…", .low))
        #expect(
            FlowControl.retryStep.completedSpoken(worktree: "feat")
                == Spoken("Retried step on feat"))
        #expect(
            FlowControl.retryStep.completedSpoken(worktree: "feat", harness: .claudeCode)
                == Spoken("Retried step on feat with Claude"))
        #expect(
            FlowControl.skipStep.busySpoken(worktree: "feat")
                == Spoken("Skipping step on feat…", .low))
        #expect(
            FlowControl.skipStep.completedSpoken(worktree: "feat")
                == Spoken("Skipped step on feat"))
        #expect(
            FlowControl.takeOver.busySpoken(worktree: "feat")
                == Spoken("Taking over feat…", .low))
        #expect(
            FlowControl.takeOver.completedSpoken(worktree: "feat") == Spoken("Took over feat"))
        #expect(
            FlowControl.dismissNotice.busySpoken(worktree: "feat")
                == Spoken("Dismissing notice on feat…", .low))
        #expect(
            FlowControl.dismissNotice.completedSpoken(worktree: "feat")
                == Spoken("Dismissed notice on feat"))
        #expect(
            FlowControl.abort.busySpoken(worktree: "feat")
                == Spoken("Aborting flow on feat…", .low))
        #expect(
            FlowControl.abort.completedSpoken(worktree: "feat") == Spoken("Aborted flow on feat"))
    }

    @Test func supervisionActionsSpeakBusyAndCompletedWords() {
        let order = OvernightOrder(
            issueUrl: "https://github.com/o/r/issues/42", repository: "o/r",
            issueNumber: 42, night: "2026-06-01", state: .queued)

        #expect(Spoken.markingNeedDone == Spoken("Marking done…", .low))
        #expect(Spoken.markedNeedDone == Spoken("Marked done"))
        #expect(Spoken.closingView("shell") == Spoken("Closing shell…", .low))
        #expect(Spoken.closedView("shell") == Spoken("Closed shell"))
        #expect(Spoken.closingWorktree("feat") == Spoken("Closing feat…", .low))
        #expect(Spoken.closedWorktree("feat") == Spoken("Closed feat"))
        #expect(
            Spoken.startingFlow(worktree: "feat", interactive: false)
                == Spoken("Starting flow on feat…", .low))
        #expect(
            Spoken.startedFlow(worktree: "feat", interactive: false)
                == Spoken("Started flow on feat"))
        #expect(
            Spoken.startingFlow(worktree: "feat", interactive: true)
                == Spoken("Starting interactive flow on feat…", .low))
        #expect(
            Spoken.startedFlow(worktree: "feat", interactive: true)
                == Spoken("Started interactive flow on feat"))
        #expect(Spoken.removingOvernightOrder(order) == Spoken("Removing #42…", .low))
        #expect(Spoken.removedOvernightOrder(order) == Spoken("Removed #42"))
        #expect(
            Spoken.clearingOvernightOrders(on: "nixos")
                == Spoken("Clearing orders on nixos…", .low))
        #expect(
            Spoken.clearedOvernightOrders(on: "nixos") == Spoken("Cleared orders on nixos"))
    }

    @Test func overnightQueueSpeaksOnlyNewStoppedReasonsAndNotices() {
        let limits = OvernightQueueLimits(
            from: "20:00", until: "08:00", freeGib: 20, perBuildGib: 20, minPercent: 10)
        let open = OvernightQueueEntry(
            machine: "nixos",
            queue: OvernightQueue(orders: [], admission: .open(limits: limits), notices: []))
        #expect(open.spoken(since: nil).isEmpty)

        let stopped = OvernightQueueEntry(
            machine: "nixos",
            queue: OvernightQueue(
                orders: [], admission: .stopped(why: "settings"),
                notices: ["brief_at ignored", "brief_at ignored"]))
        #expect(
            stopped.spoken(since: open) == [
                Spoken("Overnight queue on nixos stopped: settings", .high),
                Spoken("Overnight queue on nixos notice: brief_at ignored"),
            ])
        #expect(stopped.spoken(since: stopped).isEmpty)

        let updated = OvernightQueueEntry(
            machine: "nixos",
            queue: OvernightQueue(
                orders: [], admission: .stopped(why: "low disk"),
                notices: ["new notice", "brief_at ignored"]))
        #expect(
            updated.spoken(since: stopped) == [
                Spoken("Overnight queue on nixos stopped: low disk", .high),
                Spoken("Overnight queue on nixos notice: new notice"),
            ])

        let reordered = OvernightQueueEntry(
            machine: "nixos",
            queue: OvernightQueue(
                orders: [], admission: .stopped(why: "low disk"),
                notices: ["brief_at ignored", "new notice"]))
        #expect(reordered.spoken(since: updated).isEmpty)

        let otherMachine = OvernightQueueEntry(
            machine: "macbook",
            queue: OvernightQueue(
                orders: [], admission: .stopped(why: "low disk"),
                notices: ["new notice"]))
        #expect(
            otherMachine.spoken(since: updated) == [
                Spoken("Overnight queue on macbook stopped: low disk", .high),
                Spoken("Overnight queue on macbook notice: new notice"),
            ])
    }

    @Test func overnightQueueNormalizesBlankStoppedReasonsAndNotices() {
        let previous = OvernightQueueEntry(
            machine: "nixos",
            queue: OvernightQueue(
                orders: [], admission: .stopped(why: "low disk"),
                notices: ["new notice"]))
        let blankDetails = OvernightQueueEntry(
            machine: "nixos",
            queue: OvernightQueue(
                orders: [], admission: .stopped(why: "   "),
                notices: ["", "  \n ", " new notice "]))
        #expect(
            blankDetails.spoken(since: previous) == [
                Spoken("Overnight queue on nixos stopped", .high)
            ])
        let stillBlank = OvernightQueueEntry(
            machine: "nixos",
            queue: OvernightQueue(
                orders: [], admission: .stopped(why: ""),
                notices: ["new notice"]))
        #expect(stillBlank.spoken(since: blankDetails).isEmpty)
    }

    @Test func busDebouncesRapidSearchUpdatesUntilSearchSettleCompletes() async {
        var posted: [Spoken] = []
        let sleeps = PendingSleeps()
        let bus = AnnouncementBus(
            deliver: { posted.append($0) },
            sleep: { try await sleeps.wait(for: $0) }
        )

        bus.post(Spoken("2 issues matching d"), settles: AnnouncementBus.searchSettle)
        await Task.yield()
        bus.post(Spoken("1 issue matching da"), settles: AnnouncementBus.searchSettle)
        await Task.yield()
        #expect(sleeps.durations == [AnnouncementBus.searchSettle, AnnouncementBus.searchSettle])
        #expect(posted.isEmpty)

        sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [Spoken("1 issue matching da")])
    }
}

@MainActor
private final class PendingSleeps {
    private typealias Waiter = CheckedContinuation<Void, Error>

    private struct Entry {
        let id: UInt64
        let continuation: Waiter
    }

    private var entries: [Entry] = []
    private var nextID: UInt64 = 0
    private(set) var durations: [Duration] = []

    func wait(for duration: Duration) async throws {
        durations.append(duration)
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

    func resumeNext() {
        guard !entries.isEmpty else { return }
        entries.removeFirst().continuation.resume()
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
