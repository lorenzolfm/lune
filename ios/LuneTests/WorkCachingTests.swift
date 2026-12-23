import LunePhone
import SwiftUI
import Testing

@testable import Lune

@MainActor
struct WorkCachingTests {
    @Test func hundredItemListingReadsUniFFIOncePerItemAcrossTogglesAndSearches() throws {
        let fixture = makeHundredItemFixture()
        var listing = fixture.listing
        #expect(fixture.rawCalls() == 100)
        #expect(fixture.labelCalls() == 100)

        for index in 1...25 {
            let itemID = UInt32(index)
            let toggledIssue = listing.toggle(issueID: itemID)
            let toggledPull = listing.toggle(pullID: itemID)
            #expect(toggledIssue)
            #expect(toggledPull)
            #expect(listing.isSelected(issueID: itemID))
            #expect(listing.isSelected(pullID: itemID))
        }
        let marked = try #require(listing.marked)
        #expect(marked.issues.count == 25)
        #expect(marked.pulls.count == 25)

        let queries = [
            "issue label-0-1", "issue label-1-15", "pull draft", "pull conflicts",
            "author-0 draft", "author-1 conflicts", "#10 label-4-0", "!12 feat/branch-12",
            "item 25", "nonexistent multi term",
        ]
        for query in queries {
            _ = try #require(listing.filtered(by: query))
        }

        #expect(fixture.rawCalls() == 100)
        #expect(fixture.labelCalls() == 100)
    }

    @Test func badgeWrapLayoutReusesCachedFramesAndRecomputesOnWidthChange() {
        let layout = BadgeWrapLayout(spacing: 6)
        let badgeSizes = [
            CGSize(width: 60, height: 20),
            CGSize(width: 70, height: 20),
            CGSize(width: 50, height: 20),
            CGSize(width: 80, height: 20),
        ]
        var cache = BadgeWrapLayout.Cache()
        var measureCalls = 0
        let measure: (Int, ProposedViewSize) -> CGSize = { index, _ in
            measureCalls += 1
            return badgeSizes[index]
        }

        let first = layout.arranged(
            count: badgeSizes.count, proposedWidth: 150, cache: &cache, measure: measure)
        #expect(measureCalls == 4)
        #expect(first.frames.count == 4)
        #expect(first.frames[0].origin == CGPoint(x: 0, y: 0))
        #expect(first.frames[1].origin == CGPoint(x: 66, y: 0))
        #expect(first.frames[2].origin == CGPoint(x: 0, y: 26))
        #expect(first.frames[3].origin == CGPoint(x: 56, y: 26))
        #expect(first.size == CGSize(width: 136, height: 46))

        let placedAtProposed = layout.arranged(
            count: badgeSizes.count, proposedWidth: 150, cache: &cache, measure: measure)
        #expect(measureCalls == 4)
        #expect(placedAtProposed.frames == first.frames)

        let placedAtFitted = layout.arranged(
            count: badgeSizes.count, proposedWidth: first.size.width, cache: &cache,
            measure: measure)
        #expect(measureCalls == 4)
        #expect(placedAtFitted.frames == first.frames)

        let widened = layout.arranged(
            count: badgeSizes.count, proposedWidth: 300, cache: &cache, measure: measure)
        #expect(measureCalls == 8)
        #expect(widened.frames.allSatisfy { $0.origin.y == 0 })
        #expect(widened.size == CGSize(width: 278, height: 20))

        cache = BadgeWrapLayout.Cache()
        let invalidated = layout.arranged(
            count: badgeSizes.count, proposedWidth: 300, cache: &cache, measure: measure)
        #expect(measureCalls == 12)
        #expect(invalidated.frames == widened.frames)
    }

    private struct HundredItemFixture {
        let listing: Listing
        let issueNumbers: [FakeIssueNumber]
        let pullNumbers: [FakePullNumber]

        func rawCalls() -> Int {
            issueNumbers.reduce(0) { $0 + $1.rawCalls }
                + pullNumbers.reduce(0) { $0 + $1.rawCalls }
        }

        func labelCalls() -> Int {
            issueNumbers.reduce(0) { $0 + $1.labelCalls }
                + pullNumbers.reduce(0) { $0 + $1.labelCalls }
        }
    }

    private func makeHundredItemFixture() -> HundredItemFixture {
        let issueNumbers = (1...50).map { FakeIssueNumber(UInt32($0)) }
        let pullNumbers = (1...50).map { FakePullNumber(UInt32($0)) }
        let issues = issueNumbers.enumerated().map { index, number in
            LunePhone.Issue(
                number: number,
                title: "Issue item \(index + 1)",
                labels: (0..<16).map { "label-\(index % 5)-\($0)" }
            )
        }
        let pulls = pullNumbers.enumerated().map { index, number in
            LunePhone.Pull(
                number: number,
                title: "Pull item \(index + 1)",
                draft: index.isMultiple(of: 2),
                branch: "feat/branch-\(index + 1)",
                author: "author-\(index % 4)",
                mergeability: index.isMultiple(of: 3) ? .conflicting : .mergeable
            )
        }
        let listing = Listing(
            .work(issues: .open(issues: issues, more: false), pulls: pulls, morePulls: false),
            keeping: nil
        )
        return HundredItemFixture(
            listing: listing,
            issueNumbers: issueNumbers,
            pullNumbers: pullNumbers
        )
    }
}
