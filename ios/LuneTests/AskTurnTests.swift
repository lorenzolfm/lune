import LunePhone
import SwiftUI
import Testing

@testable import Lune

private struct Unreached: Error {}

@MainActor
struct AskTurnTests {
    @Test func aRestartedTurnMovesToTheEndWithNothingOfItsFailure() throws {
        let marked = Marked(issues: [], pulls: [])
        let failed = AskTurn(
            words: "Tackle #7", tackles: marked, steps: [.said(text: "half")],
            stopped: .failed("out of reach"))
        let later = AskTurn(words: "and then", stopped: .cancelled)
        var turns = [failed, later]

        let restarted = turns.restart(failed)
        let index = try #require(restarted)

        #expect(index == 1)
        #expect(turns.map(\.words) == ["and then", "Tackle #7"])
        #expect(turns[index].id != failed.id)
        #expect(turns[index].tackles == marked)
        #expect(turns[index].steps.isEmpty)
        #expect(turns[index].stopped == nil)
    }

    @Test func aCancelledTurnRestartsAtTheEndWithNoStepsOrStop() throws {
        let marked = Marked(issues: [], pulls: [])
        let cancelled = AskTurn(
            words: "Cancel #9", tackles: marked, steps: [.said(text: "partial")],
            stopped: .cancelled)
        let answered = AskTurn(words: "done")
        var turns = [cancelled, answered]

        let restarted = turns.restart(cancelled)
        let index = try #require(restarted)

        #expect(index == 1)
        #expect(turns.map(\.words) == ["done", "Cancel #9"])
        #expect(turns[index].id != cancelled.id)
        #expect(turns[index].tackles == marked)
        #expect(turns[index].steps.isEmpty)
        #expect(turns[index].stopped == nil)
    }

    @Test func onlyAStoppedTurnRestarts() {
        let answered = AskTurn(words: "answered")
        var turns = [answered]

        for turn in [
            answered,
            AskTurn(words: "gone failed", stopped: .failed("why")),
            AskTurn(words: "gone cancelled", stopped: .cancelled),
        ] {
            let restarted = turns.restart(turn)
            #expect(restarted == nil, "\(turn.words)")
        }
        #expect(turns.map(\.id) == [answered.id])
    }

    @Test func streamChangesRespectScrollbackUntilANewTurn() {
        var turn = AskTurn(words: "hello")
        let started = ScrollFollow(lastTurn: turn, waiting: true)
        turn.steps.append(.said(text: "partial"))
        let streamed = ScrollFollow(lastTurn: turn, waiting: true)
        turn.stopped = .cancelled
        let stopped = ScrollFollow(lastTurn: turn, waiting: true)
        let idle = ScrollFollow(lastTurn: turn, waiting: false)

        for (before, after) in [(started, streamed), (streamed, stopped), (stopped, idle)] {
            #expect(after.shouldScroll(from: before, awayFromEnd: false))
            #expect(!after.shouldScroll(from: before, awayFromEnd: true))
        }

        let retry = ScrollFollow(lastTurn: AskTurn(words: turn.words), waiting: true)
        #expect(retry.shouldScroll(from: idle, awayFromEnd: true))
        #expect(!retry.shouldScroll(from: retry, awayFromEnd: false))
    }

    @Test func scrollFollowStartsFirstTurnEvenWhenAwayAndDoesNotScrollWhenCleared() {
        let empty = ScrollFollow(lastTurn: nil, waiting: false)
        let first = ScrollFollow(lastTurn: AskTurn(words: "hello"), waiting: true)

        #expect(!empty.hasTurn)
        #expect(first.hasTurn)
        #expect(first.shouldScroll(from: empty, awayFromEnd: true))
        #expect(!empty.shouldScroll(from: first, awayFromEnd: false))
        #expect(!empty.shouldScroll(from: first, awayFromEnd: true))
    }

    @Test func talkBriefsWithoutTurnsAnchorAtTopWhileActiveTurnsAndFolderAskAnchorAtBottom() {
        #expect(TranscriptScroll.initialAnchor(isTalk: true, hasTurns: false) == .top)
        #expect(TranscriptScroll.initialAnchor(isTalk: true, hasTurns: true) == .bottom)
        #expect(TranscriptScroll.initialAnchor(isTalk: false, hasTurns: false) == .bottom)
        #expect(TranscriptScroll.initialAnchor(isTalk: false, hasTurns: true) == .bottom)
    }

    @Test func transcriptScrollThresholdAndJumpButtonRespectScrollbackAndTurnPresence() {
        #expect(!TranscriptScroll.isAwayFromEnd(contentHeight: 500, visibleMaxY: 500))
        #expect(!TranscriptScroll.isAwayFromEnd(contentHeight: 600, visibleMaxY: 500))
        #expect(TranscriptScroll.isAwayFromEnd(contentHeight: 600.5, visibleMaxY: 500))

        #expect(!TranscriptScroll.showsJumpButton(awayFromEnd: false, hasTurns: false))
        #expect(!TranscriptScroll.showsJumpButton(awayFromEnd: true, hasTurns: false))
        #expect(!TranscriptScroll.showsJumpButton(awayFromEnd: false, hasTurns: true))
        #expect(TranscriptScroll.showsJumpButton(awayFromEnd: true, hasTurns: true))
    }

    @Test func wordsWhoseSendIsCancelledStayInTheBoxWithNoFailure() async {
        let outbox = Outbox()
        outbox.typed = "keep me"
        let (entered, enter) = AsyncStream<Void>.makeStream()
        let sending = Task {
            await outbox.send { _ in
                enter.yield()
                try? await Task.sleep(for: .seconds(600))
                throw Unreached()
            }
        }
        for await _ in entered { break }
        #expect(outbox.locked)
        sending.cancel()
        let outcome = await sending.value

        #expect(outcome == .cancelled)
        #expect(outbox.outgoing == .typing)
        #expect(outbox.typed == "keep me")
        #expect(outbox.ready)
    }

    @Test func wordsThatFailOnTheirOwnSayWhy() async {
        let outbox = Outbox()
        outbox.typed = "keep me"
        await outbox.send { _ in throw Unreached() }

        guard case .failed(let words, _) = outbox.outgoing else {
            Issue.record("expected a failure, not \(outbox.outgoing)")
            return
        }
        #expect(words == "keep me")
        #expect(outbox.typed == "keep me")
    }

    @Test func listenerCancelAllCancelsActiveSendingAndListeningTasks() async {
        let listener = AskListener()
        let listeningTask = Task<Void, Never> {
            try? await Task.sleep(for: .seconds(600))
        }
        let sendingTask = Task<Void, Never> {
            try? await Task.sleep(for: .seconds(600))
        }
        listener.listening = listeningTask
        listener.sending = sendingTask

        listener.cancelAll()

        #expect(listener.listening == nil)
        #expect(listener.sending == nil)
        #expect(listeningTask.isCancelled)
        #expect(sendingTask.isCancelled)
        await listeningTask.value
        await sendingTask.value
    }

    @Test func cancelActiveTurnConfirmationInvokesAction() {
        var cancelled = false
        let confirmation = DestructiveConfirmation.cancelActiveTurn {
            cancelled = true
        }

        #expect(!confirmation.title.isEmpty)
        #expect(!confirmation.actionTitle.isEmpty)
        #expect(!confirmation.message.isEmpty)
        confirmation.action()
        #expect(cancelled)
    }

    @Test func idleDismissalSkipsConfirmationAndDismissesImmediately() {
        var events: [String] = []
        let confirmation = AskConfirmation.closing(busy: false) {
            events.append("dismiss")
        }

        #expect(confirmation == nil)
        #expect(events == ["dismiss"])
    }

    @Test func busyDismissalRequiresCancelActiveTurnConfirmationBeforeDismissing() throws {
        var events: [String] = []
        let pending = AskConfirmation.closing(busy: true) {
            events.append("dismiss")
        }
        let item = try #require(pending)
        let confirmation = item.confirmation(
            cancel: { events.append("cancel") },
            dismiss: { events.append("dismiss") },
            switchHost: { _ in events.append("switch") }
        )
        let expected = DestructiveConfirmation.cancelActiveTurn(action: {})

        #expect(item == .close)
        #expect(events.isEmpty)
        #expect(confirmation.title == expected.title)
        #expect(confirmation.actionTitle == expected.actionTitle)
        #expect(confirmation.message == expected.message)

        confirmation.action()
        #expect(events == ["cancel", "dismiss"])
    }

    @Test func talkHostSwitchRejectsEmptySameMissingAndNoCurrentHosts() {
        let machines = [
            MachineReach(name: "alpha", via: "alpha", reached: .reached),
            MachineReach(name: "beta", via: "beta", reached: .reached),
        ]

        #expect(TalkHostSwitch(to: "", from: "alpha", in: machines) == nil)
        #expect(TalkHostSwitch(to: "alpha", from: "alpha", in: machines) == nil)
        #expect(TalkHostSwitch(to: "gamma", from: "alpha", in: machines) == nil)
        #expect(TalkHostSwitch(to: "beta", from: nil, in: machines) == nil)
        #expect(TalkHostSwitch(to: "beta", from: "", in: machines) == nil)
        #expect(TalkHostSwitch(to: "beta", from: "missing", in: machines) == nil)
        #expect(TalkHostSwitch(to: "beta", from: "alpha", in: []) == nil)
        #expect(TalkHostSwitch(to: "beta", from: "alpha", in: machines)?.target == "beta")
    }

    @Test func idleHostSwitchSkipsConfirmationAndSwitchesImmediately() throws {
        let machines = [
            MachineReach(name: "alpha", via: "alpha", reached: .reached),
            MachineReach(name: "beta", via: "beta", reached: .reached),
        ]
        let hostSwitch = try #require(TalkHostSwitch(to: "beta", from: "alpha", in: machines))
        var switched: [String] = []

        let confirmation = AskConfirmation.switching(hostSwitch, busy: false) {
            switched.append(hostSwitch.target)
        }

        #expect(confirmation == nil)
        #expect(switched == ["beta"])
    }

    @Test func busyHostSwitchRequiresConfirmationBeforeSwitching() throws {
        let machines = [
            MachineReach(name: "alpha", via: "alpha", reached: .reached),
            MachineReach(name: "beta", via: "beta", reached: .reached),
        ]
        let hostSwitch = try #require(TalkHostSwitch(to: "beta", from: "alpha", in: machines))
        var events: [String] = []

        let pending = AskConfirmation.switching(hostSwitch, busy: true) {
            events.append("immediate")
        }
        let item = try #require(pending)
        let confirmation = item.confirmation(
            cancel: { events.append("cancel") },
            dismiss: { events.append("dismiss") },
            switchHost: { events.append("switch:\($0.target)") }
        )

        #expect(item == .switchHost(hostSwitch))
        #expect(events.isEmpty)
        #expect(confirmation.title == "Switch to beta?")
        #expect(confirmation.actionTitle == "Cancel turn and switch")
        #expect(confirmation.message.contains("beta"))
        #expect(confirmation.message.lowercased().contains("cancel"))
        #expect(confirmation.message.lowercased().contains("transcript"))

        confirmation.action()
        #expect(events == ["switch:beta"])
    }

    @Test func pendingConfirmationDropsRemovedOrCurrentHostSwitchWhileKeepingClose() throws {
        let alpha = MachineReach(name: "alpha", via: "alpha", reached: .reached)
        let beta = MachineReach(name: "beta", via: "beta", reached: .reached)
        let hostSwitch = try #require(TalkHostSwitch(to: "beta", from: "alpha", in: [alpha, beta]))
        let switchPending = AskConfirmation.switchHost(hostSwitch)

        #expect(switchPending.valid(for: "alpha", in: [alpha, beta]) == switchPending)
        #expect(switchPending.valid(for: "alpha", in: [alpha]) == nil)
        #expect(switchPending.valid(for: "beta", in: [alpha, beta]) == nil)
        #expect(switchPending.valid(for: nil, in: []) == nil)

        #expect(AskConfirmation.close.valid(for: "alpha", in: [alpha]) == .close)
        #expect(AskConfirmation.close.valid(for: nil, in: []) == .close)
    }
}
