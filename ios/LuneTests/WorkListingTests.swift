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

    override func label() -> String { "!\(value)" }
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
        #expect(unfiltered.pulls.map { $0.number.raw() } == [7, 88])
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
        #expect(byLabel.pulls.map { $0.number.raw() } == [88])
        #expect(issueNumbers(in: byLabel).isEmpty)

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
        let issue45 = FakeIssueNumber(45)
        let issue12 = FakeIssueNumber(12)
        let pull7 = FakePullNumber(7)

        let toggledIssue45 = listing.toggle(issue: issue45)
        #expect(toggledIssue45)
        let toggledIssue12 = listing.toggle(issue: issue12)
        #expect(toggledIssue12)
        let toggledPull7 = listing.toggle(pull: pull7)
        #expect(toggledPull7)
        #expect(listing.selectedCount == 3)
        #expect(listing.isSelected(issue: issue12))
        #expect(listing.isSelected(issue: issue45))
        #expect(listing.isSelected(pull: pull7))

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
        #expect(!refreshed.isSelected(issue: issue12))
        #expect(refreshed.isSelected(issue: issue45))
        #expect(refreshed.isSelected(pull: pull7))

        let unhosted = Listing(.unhosted, keeping: listing)
        #expect(unhosted.selectedCount == 0)
        #expect(unhosted.marked == nil)

        listing.clear()
        #expect(listing.selectedCount == 0)
        #expect(!listing.isSelected(issue: issue12))
        #expect(!listing.isSelected(issue: issue45))
        #expect(!listing.isSelected(pull: pull7))
        #expect(listing.marked == nil)
    }

    @Test func listingRejectsTogglingItemsAbsentFromListed() {
        var listing = sampleListing()
        let toggledAbsentIssue = listing.toggle(issue: FakeIssueNumber(999))
        #expect(!toggledAbsentIssue)
        let toggledAbsentPull = listing.toggle(pull: FakePullNumber(999))
        #expect(!toggledAbsentPull)
        #expect(listing.selectedCount == 0)
        #expect(listing.marked == nil)

        var unhosted = Listing(.unhosted, keeping: nil)
        let toggledUnhostedIssue = unhosted.toggle(issue: FakeIssueNumber(12))
        #expect(!toggledUnhostedIssue)
        let toggledUnhostedPull = unhosted.toggle(pull: FakePullNumber(7))
        #expect(!toggledUnhostedPull)
        #expect(unhosted.selectedCount == 0)

        var issuesOff = Listing(
            .work(issues: .off, pulls: samplePulls(), morePulls: false),
            keeping: nil
        )
        let toggledIssueWithIssuesOff = issuesOff.toggle(issue: FakeIssueNumber(12))
        #expect(!toggledIssueWithIssuesOff)
        #expect(issuesOff.selectedCount == 0)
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
        return shown.map { $0.number.raw() }
    }

    private func hasMoreIssues(in filtered: FilteredWork) -> Bool {
        guard case .open(_, let more) = filtered.issues else { return false }
        return more
    }
}

@MainActor
struct WorkReachabilityTests {
    private var offline: Reached { .unreached(why: Explained("offline"), since: nil) }

    private func reachability(_ reached: Reached) -> WorkReachability {
        WorkReachability(reach: MachineReach(name: "mac", via: "mac", reached: reached))
    }

    @Test func autoLoadGatesOfflineStatesAndTriggersOnReconnect() {
        let missing = WorkReachability(machine: "mac", in: [])
        let reached = WorkReachability(
            machine: "mac",
            in: [MachineReach(name: "mac", via: "mac", reached: .reached)]
        )

        for state in [reachability(offline), reachability(.reaching), missing] {
            #expect(!state.isReached)
            #expect(!state.shouldAutoLoad(hasListing: false, hasFailure: false))
            #expect(!state.shouldAutoLoad(hasListing: false, hasFailure: true))
            #expect(!state.shouldAutoLoad(hasListing: true, hasFailure: true))
            #expect(!state.shouldAutoLoad(hasListing: true, hasFailure: false))
        }

        #expect(reached.isReached)
        #expect(reached.away == nil)
        #expect(reached.shouldAutoLoad(hasListing: false, hasFailure: false))
        #expect(reached.shouldAutoLoad(hasListing: false, hasFailure: true))
        #expect(reached.shouldAutoLoad(hasListing: true, hasFailure: true))
        #expect(!reached.shouldAutoLoad(hasListing: true, hasFailure: false))
    }

    @Test func suppressesErrorNoticeWhileHostIsAway() {
        let unreached = reachability(offline)
        let reaching = reachability(.reaching)
        let reached = reachability(.reached)
        let missing = WorkReachability(reach: nil)

        #expect(unreached.away != nil)
        #expect(unreached.visibleError("GitHub rate limited") == nil)
        #expect(reaching.away != nil)
        #expect(reaching.visibleError("GitHub rate limited") == nil)
        #expect(reached.visibleError("GitHub rate limited") == "GitHub rate limited")
        #expect(reached.visibleError(nil) == nil)
        #expect(missing.visibleError("Host removed") == "Host removed")
    }

    @Test func gatesTackleSubmissionWhileOfflineOrEmpty() {
        #expect(!reachability(offline).canTackle(selectedCount: 0))
        #expect(!reachability(offline).canTackle(selectedCount: 2))
        #expect(!reachability(.reaching).canTackle(selectedCount: 2))
        #expect(!WorkReachability(reach: nil).canTackle(selectedCount: 2))
        #expect(!reachability(.reached).canTackle(selectedCount: 0))
        #expect(reachability(.reached).canTackle(selectedCount: 1))
        #expect(WorkReachability.canTackle(selectedCount: 3, isReached: true))
        #expect(!WorkReachability.canTackle(selectedCount: 3, isReached: false))
    }

    @Test func reconnectReloadRetainsExistingSelectionAndReenablesTackle() throws {
        let issues = [
            LunePhone.Issue(number: FakeIssueNumber(12), title: "Close sheet", labels: ["ios"])
        ]
        let pulls = [
            LunePhone.Pull(
                number: FakePullNumber(88),
                title: "Rebase stack",
                draft: false,
                branch: "fix/rebase",
                author: "alex",
                mergeability: .mergeable
            )
        ]
        var beforeDrop = Listing(
            .work(issues: .open(issues: issues, more: false), pulls: pulls, morePulls: false),
            keeping: nil
        )
        let issue12 = FakeIssueNumber(12)
        let pull88 = FakePullNumber(88)
        let toggledIssue = beforeDrop.toggle(issue: issue12)
        #expect(toggledIssue)
        let toggledPull = beforeDrop.toggle(pull: pull88)
        #expect(toggledPull)
        #expect(!reachability(offline).canTackle(selectedCount: beforeDrop.selectedCount))

        let reloaded = Listing(
            .work(issues: .open(issues: issues, more: false), pulls: pulls, morePulls: false),
            keeping: beforeDrop
        )
        #expect(reloaded.selectedCount == 2)
        #expect(reloaded.isSelected(issue: issue12))
        #expect(reloaded.isSelected(pull: pull88))
        #expect(reachability(.reached).canTackle(selectedCount: reloaded.selectedCount))
        let marked = try #require(reloaded.marked)
        #expect(marked.asked == "Tackle #12, !88")
    }
}
