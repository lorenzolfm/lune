import Accessibility
import Foundation
import LunePhone
import Testing

@testable import Lune

@MainActor
struct TurnAnnouncementsTests {
    @Test func aTurnSpeaksOnlyWhatArrivedSinceItWasLastHeard() {
        var turn = AskTurn(words: "why", steps: [.said(text: "Looking")])
        let heard = turn
        #expect(turn.spoken(since: TurnAnnouncementKey(nil)) == [Spoken("Looking", .low)])
        #expect(turn.spoken(since: TurnAnnouncementKey(heard)).isEmpty)

        turn.append(.ran(id: "1", command: "ls"))
        turn.append(.denied(id: "2"))
        #expect(
            turn.spoken(since: TurnAnnouncementKey(heard))
                == [Spoken("Ran ls", .low), .error("A command was denied")])

        let stepped = turn
        turn.stopped = .failed("out of reach")
        #expect(turn.spoken(since: TurnAnnouncementKey(stepped)) == [.error("out of reach")])
        #expect(turn.spoken(since: TurnAnnouncementKey(turn)).isEmpty)
    }

    @Test func aNewTurnSpeaksAllItsStepsWhateverTheOneBeforeItHeld() {
        let before = AskTurn(
            words: "one", steps: [.said(text: "a"), .said(text: "b")], stopped: .cancelled)
        let now = AskTurn(words: "two", steps: [.said(text: "c")], stopped: .cancelled)

        #expect(
            now.spoken(since: TurnAnnouncementKey(before)) == [
                Spoken("c", .low), Spoken("Cancelled"),
            ])
    }

    private func spoken(_ step: Step) -> Spoken? {
        TurnStep(id: 0, step: step).spoken
    }

    @Test func announcementsReuseTheDisplayedMarkdownForACompleteSample() {
        var turn = AskTurn(words: "why")
        turn.append(.said(text: "raw")) { _ in AttributedString("displayed") }
        #expect(turn.spoken(since: TurnAnnouncementKey(nil)) == [Spoken("displayed", .low)])
    }

    @Test func stepsAreSpokenShortPlainAndOnOneLine() {
        #expect(spoken(.said(text: " \n ")) == nil)
        #expect(
            spoken(.said(text: "See **this**\n\n[page](https://example.com)"))
                == Spoken("See this page", .low))
        #expect(
            spoken(.ran(id: "1", command: "cat <<E\n  a\nE")) == Spoken("Ran cat <<E a E", .low))

        let exact = String(repeating: "x", count: 200)
        #expect(spoken(.said(text: exact)) == Spoken(exact, .low))
        #expect(spoken(.said(text: exact + "y")) == Spoken(exact + "…", .low))
        #expect(
            spoken(.ran(id: "1", command: exact + "y")) == Spoken("Ran " + exact + "…", .low))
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

        turn.append(.ran(id: "1", command: "ls"))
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

        turn.append(.said(text: "Second"))
        #expect(
            before.news(
                for: turn,
                isVisible: true,
                voiceOverEnabled: false,
                switchControlEnabled: false
            ).isEmpty)
        before = TurnAnnouncementKey(turn)

        turn.append(.said(text: "Third"))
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
        #expect(spoken(.said(text: largeSaid)) == Spoken(expectedSaid, .low))

        let largeRan = "  echo   " + String(repeating: "b", count: 100_000)
        let expectedRan = "Ran echo " + String(repeating: "b", count: 195) + "…"
        #expect(spoken(.ran(id: "1", command: largeRan)) == Spoken(expectedRan, .low))

        let exact = String(repeating: "x", count: 200)
        #expect(spoken(.said(text: exact + "   \n ")) == Spoken(exact, .low))
        #expect(spoken(.ran(id: "1", command: exact + "   \n ")) == Spoken("Ran " + exact, .low))

        let oneShort = String(repeating: "x", count: 199)
        #expect(spoken(.said(text: oneShort + "   more")) == Spoken(oneShort + " …", .low))

        let padded = String(repeating: " ", count: 2048) + "**ready**"
        #expect(spoken(.said(text: padded)) == Spoken("ready", .low))

        let longLink =
            "See [link](https://example.com/" + String(repeating: "z", count: 2000) + ")"
        #expect(spoken(.said(text: longLink)) == Spoken("See link", .low))
    }

    @Test func shortSpokenTextSaysWhenMoreFollowsTheParsedPart() {
        let gap = String(repeating: " ", count: 5000)
        #expect(spoken(.said(text: "**Look**" + gap + "here")) == Spoken("Look …", .low))
        #expect(spoken(.said(text: "**Look**" + gap)) == Spoken("Look", .low))
    }
}
