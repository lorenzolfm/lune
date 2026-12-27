import Foundation
import LunePhone
import Testing

@testable import Lune

@MainActor
struct WorkReachabilityTests {
    private var offline: Reached { .unreached(why: Explained("offline"), since: nil) }

    private func reachability(_ reached: Reached) -> WorkReachability {
        WorkReachability(reach: MachineReach(name: "mac", via: "mac", reached: reached))
    }

    @Test func looksUpTheNamedHost() {
        let machines = [
            MachineReach(name: "nixos", via: "nixos", reached: offline),
            MachineReach(name: "mac", via: "mac", reached: .reached),
        ]
        #expect(WorkReachability(machine: "mac", in: machines).isReached)
        #expect(!WorkReachability(machine: "nixos", in: machines).isReached)
        #expect(WorkReachability(machine: "gone", in: machines).reach == nil)
        #expect(!reachability(.reaching).isReached)
    }

    @Test func onlyASettledRequestSkipsTheLoadOnReconnect() {
        #expect(WorkRequest.due.needsLoad)
        #expect(WorkRequest.failed("GitHub rate limited").needsLoad)
        #expect(WorkRequest.loading(UUID()).needsLoad)
        #expect(!WorkRequest.settled.needsLoad)
    }

    @Test func disconnectingDropsTheAttemptAndItsFailure() {
        let attempt = UUID()
        let loading = WorkRequest.loading(attempt)
        #expect(loading.awaits(attempt))
        #expect(loading.disconnected == .due)
        #expect(!loading.disconnected.awaits(attempt))
        #expect(WorkRequest.failed("GitHub rate limited").disconnected == .due)
        #expect(WorkRequest.due.disconnected == .due)
        #expect(WorkRequest.settled.disconnected == .settled)
    }

    @Test func aLaterAttemptIgnoresTheEarlierAnswer() {
        let orphan = UUID()
        let current = UUID()
        #expect(WorkRequest.loading(current).awaits(current))
        #expect(!WorkRequest.loading(current).awaits(orphan))
        #expect(!WorkRequest.settled.awaits(orphan))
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

    @Test func mapsReachabilityToUnavailablePlaceholderState() {
        let machines = [
            MachineReach(name: "mac", via: "mac", reached: .reached),
            MachineReach(name: "mini", via: "mini", reached: .reaching),
            MachineReach(name: "nixos", via: "nixos", reached: offline),
        ]
        #expect(reachability(.reached).unavailableState == nil)
        #expect(reachability(.reaching).unavailableState == .reaching)
        #expect(reachability(offline).unavailableState == .offline)
        #expect(WorkReachability(reach: nil).unavailableState == .removed)
        #expect(WorkReachability(machine: "mac", in: machines).unavailableState == nil)
        #expect(WorkReachability(machine: "mini", in: machines).unavailableState == .reaching)
        #expect(WorkReachability(machine: "nixos", in: machines).unavailableState == .offline)
        #expect(WorkReachability(machine: "gone", in: machines).unavailableState == .removed)
    }

    @Test func aLoadedListingKeepsThePlaceholderOnlyForARemovedHost() {
        #expect(reachability(.reached).placeholder(hasListing: false) == nil)
        #expect(reachability(.reached).placeholder(hasListing: true) == nil)
        #expect(reachability(.reaching).placeholder(hasListing: false) == .reaching)
        #expect(reachability(.reaching).placeholder(hasListing: true) == nil)
        #expect(reachability(offline).placeholder(hasListing: false) == .offline)
        #expect(reachability(offline).placeholder(hasListing: true) == nil)

        let removed = WorkReachability(reach: nil)
        #expect(removed.away == nil)
        #expect(removed.placeholder(hasListing: false) == .removed)
        #expect(removed.placeholder(hasListing: true) == .removed)
    }

    @Test func disconnectAfterFailedInitialLoadLeavesPlaceholderEligible() {
        let afterDisconnect = WorkRequest.failed("GitHub rate limited").disconnected
        #expect(afterDisconnect == .due)
        #expect(!afterDisconnect.isLoading)
        #expect(afterDisconnect.failure == nil)

        let offlineHost = reachability(offline)
        #expect(offlineHost.visibleError(afterDisconnect.failure) == nil)
        #expect(offlineHost.unavailableState == .offline)

        let reachingHost = reachability(.reaching)
        #expect(reachingHost.visibleError(afterDisconnect.failure) == nil)
        #expect(reachingHost.unavailableState == .reaching)

        let removedHost = WorkReachability(reach: nil)
        #expect(removedHost.away == nil)
        #expect(removedHost.visibleError(afterDisconnect.failure) == nil)
        #expect(removedHost.unavailableState == .removed)

        let onlineHost = reachability(.reached)
        #expect(onlineHost.visibleError(afterDisconnect.failure) == nil)
        #expect(onlineHost.unavailableState == nil)
    }
}
