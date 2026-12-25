import LunePhone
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
        let confirmation = DestructiveConfirmation.closingTurn(
            busy: false,
            cancel: { events.append("cancel") },
            dismiss: { events.append("dismiss") }
        )

        #expect(confirmation == nil)
        #expect(events == ["dismiss"])
    }

    @Test func busyDismissalRequiresCancelActiveTurnConfirmationBeforeDismissing() throws {
        var events: [String] = []
        let pending = DestructiveConfirmation.closingTurn(
            busy: true,
            cancel: { events.append("cancel") },
            dismiss: { events.append("dismiss") }
        )
        let confirmation = try #require(pending)
        let expected = DestructiveConfirmation.cancelActiveTurn(action: {})

        #expect(events.isEmpty)
        #expect(confirmation.title == expected.title)
        #expect(confirmation.actionTitle == expected.actionTitle)
        #expect(confirmation.message == expected.message)

        confirmation.action()
        #expect(events == ["cancel", "dismiss"])
    }

    @Test func idleHostSwitchSkipsConfirmationAndSwitchesImmediately() {
        var events: [String] = []
        let confirmation = DestructiveConfirmation.switchingHost(
            to: "beta",
            busy: false,
            cancel: { events.append("cancel") },
            switchHost: { events.append("switch") }
        )

        #expect(confirmation == nil)
        #expect(events == ["switch"])
    }

    @Test func busyHostSwitchRequiresConfirmationBeforeCancellingAndSwitching() throws {
        var events: [String] = []
        let pending = DestructiveConfirmation.switchingHost(
            to: "beta",
            busy: true,
            cancel: { events.append("cancel") },
            switchHost: { events.append("switch") }
        )
        let confirmation = try #require(pending)

        #expect(events.isEmpty)
        #expect(confirmation.title.contains("beta"))
        #expect(!confirmation.actionTitle.isEmpty)
        #expect(confirmation.message.contains("beta"))
        #expect(confirmation.message.lowercased().contains("cancel"))
        #expect(confirmation.message.lowercased().contains("transcript"))

        confirmation.action()
        #expect(events == ["cancel", "switch"])
    }
}
