import LunePhone
import Testing

@testable import Lune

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
        let toggledIssue = beforeDrop.toggle(issueID: 12)
        #expect(toggledIssue)
        let toggledPull = beforeDrop.toggle(pullID: 88)
        #expect(toggledPull)
        #expect(!reachability(offline).canTackle(selectedCount: beforeDrop.selectedCount))

        let reloaded = Listing(
            .work(issues: .open(issues: issues, more: false), pulls: pulls, morePulls: false),
            keeping: beforeDrop
        )
        #expect(reloaded.selectedCount == 2)
        #expect(reloaded.isSelected(issueID: 12))
        #expect(reloaded.isSelected(pullID: 88))
        #expect(reachability(.reached).canTackle(selectedCount: reloaded.selectedCount))
        let marked = try #require(reloaded.marked)
        #expect(marked.asked == "Tackle #12, !88")
    }
}
