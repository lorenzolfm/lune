import LunePhone
import SwiftUI
import Testing
import UIKit

@testable import Lune

nonisolated private final class CountingIssueNumber: IssueNumber, @unchecked Sendable {
    private let rawCallCount = LockedBox<Int>(0)
    private let labelCallCount = LockedBox<Int>(0)

    var rawCalls: Int { rawCallCount.withLock { $0 } }
    var labelCalls: Int { labelCallCount.withLock { $0 } }

    init(_ raw: UInt32) {
        super.init(unsafeFromHandle: sampleIssueNumber(raw).uniffiCloneHandle())
    }

    required init(unsafeFromHandle handle: UInt64) {
        super.init(unsafeFromHandle: handle)
    }

    override func raw() -> UInt32 {
        rawCallCount.withLock { $0 += 1 }
        return super.raw()
    }

    override func label() -> String {
        labelCallCount.withLock { $0 += 1 }
        return super.label()
    }
}

nonisolated private final class CountingPullNumber: PullNumber, @unchecked Sendable {
    private let rawCallCount = LockedBox<Int>(0)
    private let labelCallCount = LockedBox<Int>(0)

    var rawCalls: Int { rawCallCount.withLock { $0 } }
    var labelCalls: Int { labelCallCount.withLock { $0 } }

    init(_ raw: UInt32) {
        super.init(unsafeFromHandle: samplePullNumber(raw).uniffiCloneHandle())
    }

    required init(unsafeFromHandle handle: UInt64) {
        super.init(unsafeFromHandle: handle)
    }

    override func raw() -> UInt32 {
        rawCallCount.withLock { $0 += 1 }
        return super.raw()
    }

    override func label() -> String {
        labelCallCount.withLock { $0 += 1 }
        return super.label()
    }
}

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
            listing.query = query
            #expect(try #require(listing.shown).query == query)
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
        var cache: BadgeWrapLayout.Cache = nil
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

        cache = nil
        let invalidated = layout.arranged(
            count: badgeSizes.count, proposedWidth: 300, cache: &cache, measure: measure)
        #expect(measureCalls == 12)
        #expect(invalidated.frames == widened.frames)
    }

    @Test func hostedBadgesRemeasureWhenTextOrTypeSizeChanges() {
        let short = ["ios", "ux", "bug"]
        let long = ["accessibility", "needs-reproduction", "ux"]
        let width: CGFloat = 220
        let host = UIHostingController(rootView: BadgeRow(texts: short, typeSize: .large))
        #expect(fitted(host, width: width) == fresh(short, .large, width: width))

        for (texts, typeSize) in [
            (long, DynamicTypeSize.large), (long, .accessibility3), (short, .accessibility3),
            (Array(short.prefix(2)), .large),
        ] {
            let before = fitted(host, width: width)
            host.rootView = BadgeRow(texts: texts, typeSize: typeSize)
            let after = fitted(host, width: width)
            #expect(after != before)
            #expect(after == fresh(texts, typeSize, width: width))
        }
    }

    private struct BadgeRow: View {
        let texts: [String]
        let typeSize: DynamicTypeSize

        var body: some View {
            BadgeWrapLayout(spacing: 6) {
                ForEach(texts.indices, id: \.self) { index in
                    Text(texts[index]).font(.caption2).padding(.horizontal, 8)
                }
            }
            .dynamicTypeSize(typeSize)
        }
    }

    private func fresh(
        _ texts: [String], _ typeSize: DynamicTypeSize, width: CGFloat
    ) -> CGSize {
        fitted(
            UIHostingController(rootView: BadgeRow(texts: texts, typeSize: typeSize)),
            width: width)
    }

    private func fitted(_ host: UIHostingController<BadgeRow>, width: CGFloat) -> CGSize {
        host.sizeThatFits(in: CGSize(width: width, height: .greatestFiniteMagnitude))
    }

    private struct HundredItemFixture {
        let listing: Listing
        let issueNumbers: [CountingIssueNumber]
        let pullNumbers: [CountingPullNumber]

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
        let issueNumbers = (1...50).map { CountingIssueNumber(UInt32($0)) }
        let pullNumbers = (1...50).map { CountingPullNumber(UInt32($0)) }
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
