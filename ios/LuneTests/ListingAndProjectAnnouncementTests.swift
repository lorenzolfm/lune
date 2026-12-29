import Accessibility
import LunePhone
import Testing

@testable import Lune

@MainActor
struct ListingAndProjectAnnouncementTests {
    @Test func listingRetryOutcomeCopyUsesDefaultPriorityForRecovery() {
        #expect(Spoken.loadedProjects(on: "mac") == Spoken("Loaded project list on mac"))
        #expect(Spoken.loadedWorktrees(in: "lune") == Spoken("Loaded worktrees in lune"))
    }

    @Test func listingRetryKindDerivesMatchingProgressCopyAndTarget() {
        let project = sampleProjectTag(id: 7, name: "lune")

        #expect(ListingRetryKind.projects.spoken(on: "mac") == .retryingProjects(on: "mac"))
        #expect(
            ListingRetryKind.projects.target(on: "mac", previousError: "ignored")
                == .projects(machine: "mac"))
        #expect(
            ListingRetryKind.worktrees(project).spoken(on: "mac")
                == .retryingWorktrees(in: "lune"))
        #expect(
            ListingRetryKind.worktrees(project).target(on: "mac", previousError: "git failed")
                == .worktrees(ProjectSeat(machine: "mac", project: 7), previousError: "git failed"))
    }

    @Test func projectListRetryResolvesRecoveryEvenWhenRefreshAborts() {
        let target = ListingRetryTarget.projects(machine: "mac")
        let recovered = makeModel([
            makeMachine("mac", held: .kept(projects: []))
        ])

        #expect(
            ListingRetryOutcome.resolve(in: recovered, target: target, refresh: .settled)
                == Spoken.loadedProjects(on: "mac"))
        #expect(
            ListingRetryOutcome.resolve(in: recovered, target: target, refresh: .aborted)
                == Spoken.loadedProjects(on: "mac"))
    }

    @Test func projectListRetryResolvesReachedFailuresAndSuppressesOfflineOrAborted() {
        let target = ListingRetryTarget.projects(machine: "mac")
        let sameFailure = makeModel([
            makeMachine("mac", held: .unkept(why: "connection refused"))
        ])
        let changedFailure = makeModel([
            makeMachine("mac", held: .unkept(why: "timed out"))
        ])
        let offlineFailure = makeModel([
            makeMachine(
                "mac",
                reached: .unreached(why: Explained("offline"), since: nil),
                held: .unkept(why: "connection refused"))
        ])
        let reachingFailure = makeModel([
            makeMachine(
                "mac",
                reached: .reaching,
                held: .unkept(why: "connection refused"))
        ])
        let untold = makeModel([
            makeMachine("mac", held: .untold)
        ])

        #expect(
            ListingRetryOutcome.resolve(in: sameFailure, target: target, refresh: .settled)
                == Spoken.error("connection refused"))
        #expect(
            ListingRetryOutcome.resolve(in: changedFailure, target: target, refresh: .settled)
                == Spoken.error("timed out"))
        #expect(
            ListingRetryOutcome.resolve(in: offlineFailure, target: target, refresh: .settled)
                == nil)
        #expect(
            ListingRetryOutcome.resolve(in: reachingFailure, target: target, refresh: .settled)
                == nil)
        #expect(
            ListingRetryOutcome.resolve(in: sameFailure, target: target, refresh: .aborted) == nil)
        #expect(ListingRetryOutcome.resolve(in: untold, target: target, refresh: .settled) == nil)
        #expect(ListingRetryOutcome.resolve(in: nil, target: target, refresh: .settled) == nil)
    }

    @Test func worktreeRetryResolvesRecoveryEvenWhenRefreshAborts() {
        let seat = ProjectSeat(machine: "mac", project: 7)
        let target = ListingRetryTarget.worktrees(seat, previousError: "git failed")
        let recovered = makeModel([
            makeMachine(
                "mac",
                held: .kept(projects: [
                    sampleProject(id: 7, name: "lune", worktrees: [])
                ]))
        ])

        #expect(
            ListingRetryOutcome.resolve(in: recovered, target: target, refresh: .settled)
                == Spoken.loadedWorktrees(in: "lune"))
        #expect(
            ListingRetryOutcome.resolve(in: recovered, target: target, refresh: .aborted)
                == Spoken.loadedWorktrees(in: "lune"))
    }

    @Test func worktreeRetryDeduplicatesChangedFailuresAndSuppressesOfflineOrAborted() {
        let seat = ProjectSeat(machine: "mac", project: 7)
        let target = ListingRetryTarget.worktrees(seat, previousError: "git failed")
        let sameFailure = makeWorktreeFailureModel(why: "git failed")
        let offlineFailure = makeWorktreeFailureModel(
            reached: .unreached(why: Explained("offline"), since: nil),
            why: "git failed")
        let reachingFailure = makeWorktreeFailureModel(reached: .reaching, why: "git failed")
        let changedFailure = makeWorktreeFailureModel(why: "permission denied")
        let missingProject = makeModel([
            makeMachine("mac", held: .kept(projects: []))
        ])

        #expect(
            ListingRetryOutcome.resolve(in: sameFailure, target: target, refresh: .settled)
                == Spoken.error("git failed"))
        #expect(
            ListingRetryOutcome.resolve(in: offlineFailure, target: target, refresh: .settled)
                == nil)
        #expect(
            ListingRetryOutcome.resolve(in: reachingFailure, target: target, refresh: .settled)
                == nil)
        #expect(
            ListingRetryOutcome.resolve(in: changedFailure, target: target, refresh: .settled)
                == nil)
        #expect(
            ListingRetryOutcome.resolve(in: sameFailure, target: target, refresh: .aborted) == nil)
        #expect(
            ListingRetryOutcome.resolve(in: missingProject, target: target, refresh: .settled)
                == nil)
    }

    @Test func projectViewStatusMapsUnavailableUnlistedAndHealthyProjects() {
        let unavailable = copyText(key: .projectUnavailable)
        let unlistedProject = makeProject(
            id: 1, name: "lune",
            holds: .clone(worktrees: [], unopened: .unlisted(why: "git worktree list failed")))
        let untoldProject = makeProject(id: 2, name: "lune", holds: .untold)
        let listedProject = sampleProject(id: 3, name: "lune", worktrees: [])
        let folderProject = sampleProject(
            id: 4, name: "notes", worktrees: [],
            folderWorktree: sampleWorktree(id: 10, name: "notes", views: []))

        #expect(
            ProjectView.statusAnnouncement(for: nil)
                == Spoken(unavailable.summary, .high))
        #expect(
            ProjectView.statusAnnouncement(for: unlistedProject)
                == Spoken.error("git worktree list failed"))
        #expect(
            ProjectView.statusAnnouncement(for: untoldProject)
                == Spoken.error(copyText(key: .worktreesUnavailable).message))
        #expect(ProjectView.statusAnnouncement(for: listedProject) == nil)
        #expect(ProjectView.statusAnnouncement(for: folderProject) == nil)
    }

    @Test func projectViewEmptyStateShowsStartActionsForReachedEmptyCloneProjects() throws {
        let listedEmpty = sampleProject(id: 1, name: "lune", worktrees: [])
        let untoldUnopenedEmpty = makeProject(
            id: 2, name: "lune", holds: .clone(worktrees: [], unopened: .untold))

        let listedState = try #require(ProjectView.emptyState(for: listedEmpty, reached: true))
        #expect(listedState == .noWorktrees)
        #expect(listedState.title == "No worktrees yet")
        #expect(listedState.systemImage == "arrow.triangle.branch")
        #expect(
            listedState.description
                == "Start a new agent or tackle open issues and pull requests.")
        #expect(listedState.allowsStartActions)

        #expect(ProjectView.emptyState(for: untoldUnopenedEmpty, reached: true) == .noWorktrees)
    }

    @Test func projectViewEmptyStateShowsMissingFolderWithoutStartActions() throws {
        let missingEmpty = makeProject(
            id: 1,
            name: "lune",
            missing: true,
            holds: .clone(worktrees: [], unopened: .listed(subfolders: [])))
        let missingUnlisted = makeProject(
            id: 2,
            name: "lune",
            missing: true,
            holds: .clone(worktrees: [], unopened: .unlisted(why: "folder not found")))

        let missingState = try #require(ProjectView.emptyState(for: missingEmpty, reached: true))
        #expect(missingState == .missingFolder)
        #expect(missingState.title == "Project folder missing")
        #expect(missingState.systemImage == "folder.badge.questionmark")
        #expect(missingState.description == "The project folder is missing on this machine.")
        #expect(!missingState.allowsStartActions)

        #expect(ProjectView.emptyState(for: missingEmpty, reached: false) == nil)
        #expect(ProjectView.emptyState(for: missingUnlisted, reached: true) == nil)
    }

    @Test func projectViewEmptyStateSuppressesContentErrorsAndOfflineMachines() {
        let withWorktree = sampleProject(
            id: 1, name: "lune", worktrees: [sampleWorktree(id: 10, name: "wt")])
        let folderProject = sampleProject(
            id: 2, name: "notes", worktrees: [],
            folderWorktree: sampleWorktree(id: 20, name: "notes", views: []))
        let withOrchestrator = makeProject(
            id: 3,
            name: "lune",
            orchestrator: samplePinnedOrchestrator(view: sampleView()),
            holds: .clone(worktrees: [], unopened: .listed(subfolders: [])))
        let unlisted = makeProject(
            id: 4, name: "lune",
            holds: .clone(worktrees: [], unopened: .unlisted(why: "git worktree list failed")))
        let untoldHolds = makeProject(id: 5, name: "lune", holds: .untold)
        let healthyEmpty = sampleProject(id: 6, name: "lune", worktrees: [])

        #expect(ProjectView.emptyState(for: withWorktree, reached: true) == nil)
        #expect(ProjectView.emptyState(for: folderProject, reached: true) == nil)
        #expect(ProjectView.emptyState(for: withOrchestrator, reached: true) == nil)
        #expect(ProjectView.emptyState(for: unlisted, reached: true) == nil)
        #expect(ProjectView.emptyState(for: untoldHolds, reached: true) == nil)
        #expect(ProjectView.emptyState(for: healthyEmpty, reached: false) == nil)
    }

    @Test func repeatedRetryFailureOutcomesDeliverEveryTimeThroughAnnouncementBus() throws {
        var delivered: [Spoken] = []
        let bus = AnnouncementBus(deliver: { delivered.append($0) })
        let seat = ProjectSeat(machine: "mac", project: 7)
        let target = ListingRetryTarget.worktrees(seat, previousError: "git failed")
        let failingModel = makeModel([
            makeMachine(
                "mac",
                held: .kept(projects: [
                    makeProject(
                        id: 7, name: "lune",
                        holds: .clone(worktrees: [], unopened: .unlisted(why: "git failed")))
                ]))
        ])

        let first = try #require(
            ListingRetryOutcome.resolve(in: failingModel, target: target, refresh: .settled))
        bus.post(first)
        let firstCue = bus.cue

        let second = try #require(
            ListingRetryOutcome.resolve(in: failingModel, target: target, refresh: .settled))
        bus.post(second)
        let secondCue = bus.cue

        #expect(first == Spoken.error("git failed"))
        #expect(second == Spoken.error("git failed"))
        #expect(firstCue.sequence == 1)
        #expect(secondCue.sequence == 2)
        #expect(firstCue != secondCue)
        #expect(delivered == [Spoken.error("git failed"), Spoken.error("git failed")])
    }

    private func makeModel(_ machines: [Machine]) -> Model {
        Model(machines: machines, inbox: [], flows: [], needs: [], subscriptions: [])
    }

    private func makeWorktreeFailureModel(
        reached: Reached = .reached,
        why: String
    ) -> Model {
        makeModel([
            makeMachine(
                "mac",
                reached: reached,
                held: .kept(projects: [
                    makeProject(
                        id: 7, name: "lune",
                        holds: .clone(worktrees: [], unopened: .unlisted(why: why)))
                ]))
        ])
    }

    private func makeMachine(
        _ name: String,
        reached: Reached = .reached,
        held: Held
    ) -> Machine {
        Machine(
            name: name,
            at: At(via: name, on: nil),
            reached: reached,
            mainOrchestrator: nil,
            held: held,
            tally: Tally(waiting: 0, dots: 0, busy: 0))
    }

    private func makeProject(
        id: UInt64,
        name: String,
        missing: Bool = false,
        orchestrator: PinnedOrchestrator? = nil,
        holds: Holds
    ) -> Project {
        Project(
            tag: sampleProjectTag(id: id, name: name),
            dir: "/tmp/\(name)",
            missing: missing,
            orchestrator: orchestrator,
            holds: holds,
            tally: Tally(waiting: 0, dots: 0, busy: 0))
    }
}
