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
