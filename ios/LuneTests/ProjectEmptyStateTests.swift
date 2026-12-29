import LunePhone
import Testing

@testable import Lune

@MainActor
struct ProjectEmptyStateTests {
    @Test func showsStartActionsForReachedEmptyCloneProjects() throws {
        let listedEmpty = sampleProject(id: 1, name: "lune", worktrees: [])
        let untoldUnopenedEmpty = makeProject(
            id: 2, name: "lune", holds: .clone(worktrees: [], unopened: .untold))
        let closedWorktreesOnly = makeProject(
            id: 3, name: "lune",
            holds: .clone(worktrees: [], unopened: .listed(subfolders: ["main", "feat"])))

        let listedState = try #require(ProjectView.emptyState(for: listedEmpty, reached: true))
        #expect(listedState == .noWorktrees)
        #expect(listedState.title == "No worktrees yet")
        #expect(listedState.systemImage == "arrow.triangle.branch")
        #expect(
            listedState.description
                == "Start a new agent or tackle open issues and pull requests.")
        #expect(listedState.allowsStartActions)

        #expect(ProjectView.emptyState(for: untoldUnopenedEmpty, reached: true) == .noWorktrees)

        let closedState = try #require(
            ProjectView.emptyState(for: closedWorktreesOnly, reached: true))
        #expect(closedState == .noOpenWorktrees)
        #expect(closedState.title == "No open worktrees")
        #expect(closedState.systemImage == "arrow.triangle.branch")
        #expect(
            closedState.description
                == "Start a new agent or tackle open issues and pull requests.")
        #expect(closedState.allowsStartActions)
    }

    @Test func showsMissingFolderWithoutStartActions() throws {
        let missingEmpty = makeProject(
            id: 1,
            name: "lune",
            missing: true,
            holds: .clone(worktrees: [], unopened: .listed(subfolders: [])))
        let missingWithUnopened = makeProject(
            id: 2,
            name: "lune",
            missing: true,
            holds: .clone(worktrees: [], unopened: .listed(subfolders: ["main"])))
        let missingUntoldUnopened = makeProject(
            id: 3,
            name: "lune",
            missing: true,
            holds: .clone(worktrees: [], unopened: .untold))
        let missingUnlisted = makeProject(
            id: 4,
            name: "lune",
            missing: true,
            holds: .clone(worktrees: [], unopened: .unlisted(why: "folder not found")))
        let missingWithOrchestrator = makeProject(
            id: 5,
            name: "lune",
            missing: true,
            orchestrator: samplePinnedOrchestrator(view: sampleView()),
            holds: .clone(worktrees: [], unopened: .listed(subfolders: [])))
        let missingWithWorktree = makeProject(
            id: 6,
            name: "lune",
            missing: true,
            holds: .clone(
                worktrees: [sampleWorktree(id: 10, name: "wt")],
                unopened: .listed(subfolders: [])))

        let missingState = try #require(ProjectView.emptyState(for: missingEmpty, reached: true))
        #expect(missingState == .missingFolder)
        #expect(missingState.title == "Project folder missing")
        #expect(missingState.systemImage == "folder.badge.questionmark")
        #expect(missingState.description == "The project folder is missing on this machine.")
        #expect(!missingState.allowsStartActions)

        #expect(
            ProjectView.emptyState(for: missingWithUnopened, reached: true) == .missingFolder)
        #expect(
            ProjectView.emptyState(for: missingUntoldUnopened, reached: true) == .missingFolder)
        #expect(ProjectView.emptyState(for: missingEmpty, reached: false) == nil)
        #expect(ProjectView.emptyState(for: missingUnlisted, reached: true) == nil)
        #expect(ProjectView.emptyState(for: missingWithOrchestrator, reached: true) == nil)
        #expect(ProjectView.emptyState(for: missingWithWorktree, reached: true) == nil)
    }

    @Test func suppressesContentErrorsAndOfflineMachines() {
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
