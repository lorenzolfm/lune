import LunePhone
import SwiftUI
import Testing

@testable import Lune

@MainActor
struct TranscriptScrollTests {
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
        let pending = ScrollFollow(lastTurn: nil, waiting: true)
        let first = ScrollFollow(lastTurn: AskTurn(words: "hello"), waiting: true)

        #expect(!empty.hasTurn)
        #expect(!pending.shouldScroll(from: empty, awayFromEnd: false))
        #expect(!pending.showsJumpButton(awayFromEnd: true))
        #expect(first.hasTurn)
        #expect(first.shouldScroll(from: pending, awayFromEnd: false))
        #expect(first.shouldScroll(from: empty, awayFromEnd: true))
        #expect(!empty.shouldScroll(from: first, awayFromEnd: false))
        #expect(!empty.shouldScroll(from: first, awayFromEnd: true))
    }

    @Test func talkBriefsWithoutTurnsAnchorAtTopWhileActiveTurnsAndFolderAskAnchorAtBottom() {
        let empty = ScrollFollow(lastTurn: nil, waiting: false)
        let active = ScrollFollow(lastTurn: AskTurn(words: "hello"), waiting: true)

        #expect(empty.initialAnchor(isTalk: true) == .top)
        #expect(active.initialAnchor(isTalk: true) == .bottom)
        #expect(empty.initialAnchor(isTalk: false) == .bottom)
        #expect(active.initialAnchor(isTalk: false) == .bottom)
    }

    @Test func jumpButtonRequiresBothScrollbackAndATurn() {
        let empty = ScrollFollow(lastTurn: nil, waiting: false)
        let active = ScrollFollow(lastTurn: AskTurn(words: "hello"), waiting: true)

        #expect(!empty.showsJumpButton(awayFromEnd: false))
        #expect(!empty.showsJumpButton(awayFromEnd: true))
        #expect(!active.showsJumpButton(awayFromEnd: false))
        #expect(active.showsJumpButton(awayFromEnd: true))
    }

    @Test func scrollbackExcludesInsetsAndPullToRefreshOverscroll() {
        var geometry = ScrollGeometry(
            contentOffset: CGPoint(x: 0, y: 180),
            contentSize: CGSize(width: 320, height: 700),
            contentInsets: EdgeInsets(top: 20, leading: 0, bottom: 80, trailing: 0),
            containerSize: CGSize(width: 320, height: 600)
        )

        #expect(!TranscriptScroll.isAwayFromEnd(geometry))
        geometry.contentOffset.y = 80
        #expect(!TranscriptScroll.isAwayFromEnd(geometry))
        geometry.contentOffset.y = 79.5
        #expect(TranscriptScroll.isAwayFromEnd(geometry))
        geometry.contentOffset.y = -120
        #expect(TranscriptScroll.isAwayFromEnd(geometry))
        geometry.contentSize.height = 600
        #expect(!TranscriptScroll.isAwayFromEnd(geometry))
        geometry.containerSize.height = 0
        #expect(!TranscriptScroll.isAwayFromEnd(geometry))
    }
}
