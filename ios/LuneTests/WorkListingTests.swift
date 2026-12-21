import LunePhone
import Testing

@testable import Lune

private nonisolated final class FakeIssueNumber: IssueNumber, @unchecked Sendable {
    private let value: UInt32

    init(_ value: UInt32) {
        self.value = value
        super.init(noHandle: .init())
    }

    required init(unsafeFromHandle handle: UInt64) {
        self.value = 0
        super.init(unsafeFromHandle: handle)
    }

    override func raw() -> UInt32 { value }

    override func label() -> String { "#\(value)" }
}

private nonisolated final class FakePullNumber: PullNumber, @unchecked Sendable {
    private let value: UInt32

    init(_ value: UInt32) {
        self.value = value
        super.init(noHandle: .init())
    }

    required init(unsafeFromHandle handle: UInt64) {
        self.value = 0
        super.init(unsafeFromHandle: handle)
    }

    override func raw() -> UInt32 { value }

    override func label() -> String { "#\(value)" }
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

        #expect(!unfiltered.isFiltering)
        #expect(unfiltered.hasMatches)
        #expect(issueNumbers(in: unfiltered) == [12, 45])
        #expect(unfiltered.pulls.map { $0.number.raw() } == [7, 88])
    }

    @Test func filtersIssuesByNumberTitleAndLabels() throws {
        let listing = sampleListing()

        let byNumber = try #require(listing.filtered(by: "#45"))
        #expect(byNumber.isFiltering)
        #expect(issueNumbers(in: byNumber) == [45])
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

        let byNumber = try #require(listing.filtered(by: "88"))
        #expect(byNumber.pulls.map { $0.number.raw() } == [88])
        #expect(issueNumbers(in: byNumber).isEmpty)

        let byTitle = try #require(listing.filtered(by: "searchable"))
        #expect(byTitle.pulls.map { $0.number.raw() } == [7])

        let byBranch = try #require(listing.filtered(by: "fix/rebase"))
        #expect(byBranch.pulls.map { $0.number.raw() } == [88])

        let byAuthor = try #require(listing.filtered(by: "maria"))
        #expect(byAuthor.pulls.map { $0.number.raw() } == [7])

        let byDraft = try #require(listing.filtered(by: "draft"))
        #expect(byDraft.pulls.map { $0.number.raw() } == [7])

        let byConflicts = try #require(listing.filtered(by: "conflicts"))
        #expect(byConflicts.pulls.map { $0.number.raw() } == [88])
    }

    @Test func multiTermQueryRequiresEveryTermToMatch() throws {
        let listing = sampleListing()

        let matched = try #require(listing.filtered(by: "maria draft"))
        #expect(matched.pulls.map { $0.number.raw() } == [7])
        #expect(issueNumbers(in: matched).isEmpty)

        let unmatched = try #require(listing.filtered(by: "maria conflicts"))
        #expect(unmatched.isFiltering)
        #expect(!unmatched.hasMatches)
        #expect(issueNumbers(in: unmatched).isEmpty)
        #expect(unmatched.pulls.isEmpty)
    }

    @Test func selectionPreservesCheckedItemsAndClearsAllAtOnce() {
        var selection = WorkSelection<UInt32, UInt32>(issues: [12, 45], pulls: [7])
        #expect(selection.selectedCount == 3)

        let kept = selection.intersecting(issues: [45, 99], pulls: [7, 88])
        #expect(kept.issues == [45])
        #expect(kept.pulls == [7])
        #expect(kept.selectedCount == 2)

        selection.clear()
        #expect(selection.issues.isEmpty)
        #expect(selection.pulls.isEmpty)
        #expect(selection.selectedCount == 0)
    }

    @Test func listingClearResetsSelectionAndMarked() {
        var listing = sampleListing()
        listing.clear()
        #expect(listing.issues.isEmpty)
        #expect(listing.pulls.isEmpty)
        #expect(listing.selectedCount == 0)
        #expect(listing.marked == nil)
    }

    private func sampleListing() -> Listing {
        Listing(
            .work(
                issues: .open(issues: sampleIssues(), more: true),
                pulls: samplePulls(),
                morePulls: false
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
        return shown.map { $0.number.raw() }
    }
}
