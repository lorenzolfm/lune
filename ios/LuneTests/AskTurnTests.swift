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

    @Test func onlyAFailedTurnRestarts() {
        let answered = AskTurn(words: "answered")
        let cancelled = AskTurn(words: "cancelled", stopped: .cancelled)
        var turns = [answered, cancelled]

        for turn in [answered, cancelled, AskTurn(words: "gone", stopped: .failed("why"))] {
            let restarted = turns.restart(turn)
            #expect(restarted == nil, "\(turn.words)")
        }
        #expect(turns.map(\.id) == [answered.id, cancelled.id])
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
        await sending.value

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
}
