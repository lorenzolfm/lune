import LunePhone
import Testing

@testable import Lune

nonisolated final class FakeIssueNumber: IssueNumber, @unchecked Sendable {
    private let value: UInt32
    private let rawCallCount = LockedBox<Int>(0)
    private let labelCallCount = LockedBox<Int>(0)

    var rawCalls: Int { rawCallCount.withLock { $0 } }
    var labelCalls: Int { labelCallCount.withLock { $0 } }

    init(_ value: UInt32) {
        self.value = value
        super.init(noHandle: .init())
    }

    required init(unsafeFromHandle handle: UInt64) {
        self.value = 0
        super.init(unsafeFromHandle: handle)
    }

    override func raw() -> UInt32 {
        rawCallCount.withLock { $0 += 1 }
        return value
    }

    override func label() -> String {
        labelCallCount.withLock { $0 += 1 }
        return "#\(value)"
    }
}

nonisolated final class FakePullNumber: PullNumber, @unchecked Sendable {
    private let value: UInt32
    private let rawCallCount = LockedBox<Int>(0)
    private let labelCallCount = LockedBox<Int>(0)

    var rawCalls: Int { rawCallCount.withLock { $0 } }
    var labelCalls: Int { labelCallCount.withLock { $0 } }

    init(_ value: UInt32) {
        self.value = value
        super.init(noHandle: .init())
    }

    required init(unsafeFromHandle handle: UInt64) {
        self.value = 0
        super.init(unsafeFromHandle: handle)
    }

    override func raw() -> UInt32 {
        rawCallCount.withLock { $0 += 1 }
        return value
    }

    override func label() -> String {
        labelCallCount.withLock { $0 += 1 }
        return "!\(value)"
    }
}

@MainActor
struct WorkListingTests {
    @Test func unhostedAndEmptyRepositoriesHaveNoSelectableItems() {
        let unhosted = Listing(.unhosted, keeping: nil)
        #expect(!unhosted.hasSelectableItems)
        #expect(unhosted.filtered(by: "bug") == nil)

        let emptyOpen = Listing(
            .work(issues: .open(issues: [], more: false), pulls: [], morePulls: false),
            keeping: nil
        )
        #expect(!emptyOpen.hasSelectableItems)

        let issuesOffEmpty = Listing(
            .work(issues: .off, pulls: [], morePulls: false),
            keeping: nil
        )
        #expect(!issuesOffEmpty.hasSelectableItems)
    }

    @Test func populatedRepositoryReportsSelectableItems() {
        let listing = sampleListing()
        #expect(listing.hasSelectableItems)

        let onlyPulls = Listing(
            .work(issues: .off, pulls: [samplePulls()[0]], morePulls: false),
            keeping: nil
        )
        #expect(onlyPulls.hasSelectableItems)
    }

    @Test func emptyOrWhitespaceQueryReturnsAllItemsWithoutFiltering() throws {
        let listing = sampleListing()
        let unfiltered = try #require(listing.filtered(by: "   \n "))

        #expect(unfiltered.mode == .unfiltered)
        #expect(!unfiltered.isFiltering)
        #expect(unfiltered.query == nil)
        #expect(unfiltered.hasMatches)
        #expect(issueNumbers(in: unfiltered) == [12, 45])
        #expect(hasMoreIssues(in: unfiltered))
        #expect(unfiltered.pulls.map(\.rawID) == [7, 88])
        #expect(unfiltered.morePulls)
    }

    @Test func filtersIssuesByNumberTitleAndLabelsAndSuppressesMoreFlag() throws {
        let listing = sampleListing()

        let byNumber = try #require(listing.filtered(by: "  #45  "))
        #expect(byNumber.mode == .filtered(query: "#45"))
        #expect(byNumber.isFiltering)
        #expect(byNumber.query == "#45")
        #expect(issueNumbers(in: byNumber) == [45])
        #expect(!hasMoreIssues(in: byNumber))
        #expect(!byNumber.morePulls)
        #expect(byNumber.pulls.isEmpty)

        let byRawNumber = try #require(listing.filtered(by: "12"))
        #expect(issueNumbers(in: byRawNumber) == [12])

        let byTitle = try #require(listing.filtered(by: "DARK MODE"))
        #expect(issueNumbers(in: byTitle) == [45])

        let byLabel = try #require(listing.filtered(by: "ios"))
        #expect(issueNumbers(in: byLabel) == [12])
    }

    @Test func filtersPullsByNumberTitleBranchAuthorAndBadges() throws {
        let listing = sampleListing()

        let byLabel = try #require(listing.filtered(by: "!88"))
        #expect(byLabel.pulls.map(\.rawID) == [88])
        #expect(issueNumbers(in: byLabel).isEmpty)

        let byNumber = try #require(listing.filtered(by: "88"))
        #expect(byNumber.pulls.map(\.rawID) == [88])
        #expect(issueNumbers(in: byNumber).isEmpty)

        let byTitle = try #require(listing.filtered(by: "searchable"))
        #expect(byTitle.pulls.map(\.rawID) == [7])

        let byBranch = try #require(listing.filtered(by: "fix/rebase"))
        #expect(byBranch.pulls.map(\.rawID) == [88])

        let byAuthor = try #require(listing.filtered(by: "maria"))
        #expect(byAuthor.pulls.map(\.rawID) == [7])

        let byDraft = try #require(listing.filtered(by: "draft"))
        #expect(byDraft.pulls.map(\.rawID) == [7])

        let byConflicts = try #require(listing.filtered(by: "conflicts"))
        #expect(byConflicts.pulls.map(\.rawID) == [88])
    }

    @Test func multiTermQueryRequiresEveryTermToMatch() throws {
        let listing = sampleListing()

        let matched = try #require(listing.filtered(by: "maria draft"))
        #expect(matched.pulls.map(\.rawID) == [7])
        #expect(issueNumbers(in: matched).isEmpty)

        let unmatched = try #require(listing.filtered(by: "maria conflicts"))
        #expect(unmatched.mode == .filtered(query: "maria conflicts"))
        #expect(unmatched.isFiltering)
        #expect(!unmatched.hasMatches)
        #expect(issueNumbers(in: unmatched).isEmpty)
        #expect(unmatched.pulls.isEmpty)
    }

    @Test func oversizedQueryWithManyTermsStaysBounded() throws {
        let listing = sampleListing()
        let repeated = Array(repeating: "a", count: 120).joined(separator: " ") + "   "

        let result = try #require(listing.filtered(by: repeated))
        #expect(result.isFiltering)
        #expect(!result.hasMatches)
    }

    @Test func listingTogglesFormatsMarkedPreservesValidSelectionAndClears() throws {
        var listing = sampleListing()
        let toggledIssue45 = listing.toggle(issueID: 45)
        #expect(toggledIssue45)
        let toggledIssue12 = listing.toggle(issueID: 12)
        #expect(toggledIssue12)
        let toggledPull7 = listing.toggle(pullID: 7)
        #expect(toggledPull7)
        #expect(listing.selectedCount == 3)
        #expect(listing.isSelected(issueID: 12))
        #expect(listing.isSelected(issueID: 45))
        #expect(listing.isSelected(pullID: 7))

        let marked = try #require(listing.marked)
        #expect(marked.issues.map { $0.raw() } == [12, 45])
        #expect(marked.pulls.map { $0.raw() } == [7])
        #expect(marked.asked == "Tackle #12, #45, !7")

        let refreshed = Listing(
            .work(
                issues: .open(issues: [sampleIssues()[1]], more: false),
                pulls: [samplePulls()[0]],
                morePulls: false
            ),
            keeping: listing
        )
        #expect(refreshed.selectedCount == 2)
        #expect(!refreshed.isSelected(issueID: 12))
        #expect(refreshed.isSelected(issueID: 45))
        #expect(refreshed.isSelected(pullID: 7))

        let unhosted = Listing(.unhosted, keeping: listing)
        #expect(unhosted.selectedCount == 0)
        #expect(unhosted.marked == nil)

        listing.clear()
        #expect(listing.selectedCount == 0)
        #expect(!listing.isSelected(issueID: 12))
        #expect(!listing.isSelected(issueID: 45))
        #expect(!listing.isSelected(pullID: 7))
        #expect(listing.marked == nil)
    }

    @Test func listingRejectsTogglingItemsAbsentFromListed() {
        var listing = sampleListing()
        let toggledAbsentIssue = listing.toggle(issueID: 999)
        #expect(!toggledAbsentIssue)
        let toggledAbsentPull = listing.toggle(pullID: 999)
        #expect(!toggledAbsentPull)
        #expect(listing.selectedCount == 0)
        #expect(listing.marked == nil)

        var unhosted = Listing(.unhosted, keeping: nil)
        let toggledUnhostedIssue = unhosted.toggle(issueID: 12)
        #expect(!toggledUnhostedIssue)
        let toggledUnhostedPull = unhosted.toggle(pullID: 7)
        #expect(!toggledUnhostedPull)
        #expect(unhosted.selectedCount == 0)

        var issuesOff = Listing(
            .work(issues: .off, pulls: samplePulls(), morePulls: false),
            keeping: nil
        )
        let toggledIssueWithIssuesOff = issuesOff.toggle(issueID: 12)
        #expect(!toggledIssueWithIssuesOff)
        #expect(issuesOff.selectedCount == 0)
    }

    @Test func settingTheQueryRefiltersAndKeepsSelection() throws {
        var listing = sampleListing()
        #expect(try #require(listing.shown).mode == .unfiltered)
        listing.toggle(issueID: 12)

        listing.query = " dark "
        let filtered = try #require(listing.shown)
        #expect(filtered.mode == .filtered(query: "dark"))
        #expect(issueNumbers(in: filtered) == [45])
        #expect(filtered.pulls.isEmpty)
        #expect(listing.isSelected(issueID: 12))

        listing.query = ""
        let unfiltered = try #require(listing.shown)
        #expect(unfiltered.mode == .unfiltered)
        #expect(issueNumbers(in: unfiltered) == [12, 45])
        #expect(hasMoreIssues(in: unfiltered))
    }

    @Test func refreshRefiltersNewItemsAndDropsTheQueryWhenNothingIsSelectable() throws {
        var listing = sampleListing()
        listing.query = "searchable"
        #expect(try #require(listing.shown).pulls.map(\.rawID) == [7])

        let refreshed = Listing(
            .work(issues: .off, pulls: [samplePulls()[1]], morePulls: false),
            keeping: listing
        )
        #expect(refreshed.query == "searchable")
        let shown = try #require(refreshed.shown)
        #expect(shown.mode == .filtered(query: "searchable"))
        #expect(!shown.hasMatches)

        let emptied = Listing(
            .work(issues: .off, pulls: [], morePulls: false), keeping: listing)
        #expect(emptied.query.isEmpty)
        #expect(try #require(emptied.shown).mode == .unfiltered)

        let unhosted = Listing(.unhosted, keeping: listing)
        #expect(unhosted.query.isEmpty)
        #expect(unhosted.shown == nil)
    }

    @Test func sectionVisibilityShowsBothWhenUnfilteredAndHidesEmptySectionsWhenFiltering() throws {
        let listing = sampleListing()

        let unfiltered = try #require(listing.filtered(by: ""))
        #expect(unfiltered.showsIssuesSection)
        #expect(unfiltered.showsPullsSection)

        let issueOnly = try #require(listing.filtered(by: "dark mode"))
        #expect(issueOnly.hasMatches)
        #expect(issueOnly.showsIssuesSection)
        #expect(!issueOnly.showsPullsSection)

        let pullOnly = try #require(listing.filtered(by: "searchable"))
        #expect(pullOnly.hasMatches)
        #expect(!pullOnly.showsIssuesSection)
        #expect(pullOnly.showsPullsSection)

        let bothMatching = try #require(listing.filtered(by: "a"))
        #expect(bothMatching.hasMatches)
        #expect(bothMatching.showsIssuesSection)
        #expect(bothMatching.showsPullsSection)

        let noMatches = try #require(listing.filtered(by: "nonexistent"))
        #expect(!noMatches.hasMatches)
        #expect(!noMatches.showsIssuesSection)
        #expect(!noMatches.showsPullsSection)
    }

    @Test func sectionVisibilityHandlesRepositoriesWithIssuesOff() throws {
        let issuesOff = Listing(
            .work(issues: .off, pulls: samplePulls(), morePulls: false),
            keeping: nil
        )

        let unfiltered = try #require(issuesOff.filtered(by: ""))
        #expect(!unfiltered.isFiltering)
        #expect(unfiltered.showsIssuesSection)
        #expect(unfiltered.showsPullsSection)

        let matchingPull = try #require(issuesOff.filtered(by: "rebase"))
        #expect(matchingPull.isFiltering)
        #expect(matchingPull.hasMatches)
        #expect(!matchingPull.showsIssuesSection)
        #expect(matchingPull.showsPullsSection)

        let unmatched = try #require(issuesOff.filtered(by: "nonexistent"))
        #expect(unmatched.isFiltering)
        #expect(!unmatched.hasMatches)
        #expect(!unmatched.showsIssuesSection)
        #expect(!unmatched.showsPullsSection)
    }

    private func sampleListing() -> Listing {
        Listing(
            .work(
                issues: .open(issues: sampleIssues(), more: true),
                pulls: samplePulls(),
                morePulls: true
            ),
            keeping: nil
        )
    }

    private func sampleIssues() -> [LunePhone.Issue] {
        [
            LunePhone.Issue(
                number: FakeIssueNumber(12),
                title: "Close tackle sheet in one tap",
                labels: ["ios", "ux"]
            ),
            LunePhone.Issue(
                number: FakeIssueNumber(45),
                title: "Adjust dark mode contrast",
                labels: ["accessibility"]
            ),
        ]
    }

    private func samplePulls() -> [LunePhone.Pull] {
        [
            LunePhone.Pull(
                number: FakePullNumber(7),
                title: "Add searchable picker to WorkView",
                draft: true,
                branch: "feat/searchable-work",
                author: "maria",
                mergeability: .mergeable
            ),
            LunePhone.Pull(
                number: FakePullNumber(88),
                title: "Rebase navigation stack",
                draft: false,
                branch: "fix/rebase-nav",
                author: "alex",
                mergeability: .conflicting
            ),
        ]
    }

    private func issueNumbers(in filtered: FilteredWork) -> [UInt32] {
        guard case .open(let shown, _) = filtered.issues else { return [] }
        return shown.map(\.rawID)
    }

    private func hasMoreIssues(in filtered: FilteredWork) -> Bool {
        guard case .open(_, let more) = filtered.issues else { return false }
        return more
    }
}
