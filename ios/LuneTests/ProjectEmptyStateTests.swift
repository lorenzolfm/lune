import Accessibility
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

    @Test func gatesStartMenuOnProjectFolderPresence() {
        let healthyEmpty = sampleProject(id: 1, name: "lune", worktrees: [])
        let healthyWithWorktree = sampleProject(
            id: 2, name: "lune", worktrees: [sampleWorktree(id: 10, name: "wt")])
        let healthyFolder = sampleProject(
            id: 3, name: "notes", worktrees: [],
            folderWorktree: sampleWorktree(id: 11, name: "notes", views: []))
        let missingEmpty = makeProject(
            id: 4,
            name: "lune",
            missing: true,
            holds: .clone(worktrees: [], unopened: .listed(subfolders: [])))
        let missingWithWorktree = makeProject(
            id: 5,
            name: "lune",
            missing: true,
            holds: .clone(
                worktrees: [sampleWorktree(id: 12, name: "wt")],
                unopened: .listed(subfolders: [])))
        let missingWithOrchestrator = makeProject(
            id: 6,
            name: "lune",
            missing: true,
            orchestrator: samplePinnedOrchestrator(view: sampleView()),
            holds: .clone(worktrees: [], unopened: .listed(subfolders: [])))
        let missingFolder = makeProject(
            id: 7,
            name: "notes",
            missing: true,
            holds: .folder(worktree: sampleWorktree(id: 13, name: "notes", views: [])))

        #expect(ProjectView.allowsStartMenu(for: healthyEmpty))
        #expect(ProjectView.allowsStartMenu(for: healthyWithWorktree))
        #expect(ProjectView.allowsStartMenu(for: healthyFolder))
        #expect(!ProjectView.allowsStartMenu(for: missingEmpty))
        #expect(!ProjectView.allowsStartMenu(for: missingWithWorktree))
        #expect(!ProjectView.allowsStartMenu(for: missingWithOrchestrator))
        #expect(!ProjectView.allowsStartMenu(for: missingFolder))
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

@MainActor
struct WorktreeEmptyStateTests {
    @Test func derivesWorktreeEmptyStateCopyFromFlowStartability() throws {
        let populated = sampleWorktree(id: 0, name: "busy", views: [sampleView()])
        #expect(WorktreeEmptyState(worktree: populated, reached: true, busy: nil) == nil)

        let idle = try #require(
            WorktreeEmptyState(
                worktree: sampleWorktree(id: 1, name: "feat"), reached: true, busy: nil))
        #expect(idle == .askAndStartFlow(.enabled))
        #expect(idle.title == "No views listed")
        #expect(idle.systemImage == "rectangle.on.rectangle.slash")
        #expect(idle.description == "Ask an agent in this worktree or start a PR flow.")
        #expect(idle.canAsk)
        #expect(idle.startFlow == .enabled)

        let merged = try #require(
            WorktreeEmptyState(
                worktree: makeWorktree(
                    id: 2, flow: .active(flow: sampleFlowEntry(state: .merged).flow)),
                reached: true,
                busy: nil))
        #expect(merged == .askAndStartFlow(.enabled))
        #expect(merged.description == "Ask an agent in this worktree or start a PR flow.")

        let running = try #require(
            WorktreeEmptyState(
                worktree: makeWorktree(
                    id: 3, flow: .active(flow: sampleFlowEntry(state: .running).flow)),
                reached: true,
                busy: nil))
        #expect(running == .askOnly(canAsk: true))
        #expect(running.description == "Ask an agent in this worktree.")
        #expect(running.startFlow == nil)

        let unread = try #require(
            WorktreeEmptyState(
                worktree: makeWorktree(id: 4, flow: .unread(why: "flow unreadable")),
                reached: true,
                busy: nil))
        #expect(unread == .askOnly(canAsk: true))
        #expect(unread.description == "Ask an agent in this worktree.")
        #expect(unread.startFlow == nil)
    }

    @Test func matchesWorktreeHeaderDisableRulesOnEmptyWorktreeState() throws {
        let startable = makeWorktree(id: 1, flow: .none)
        let running = makeWorktree(
            id: 2, flow: .active(flow: sampleFlowEntry(state: .running).flow))

        let offline = try #require(
            WorktreeEmptyState(worktree: startable, reached: false, busy: nil))
        #expect(offline == .askAndStartFlow(.disabled(canAsk: true)))
        #expect(offline.canAsk)
        #expect(offline.startFlow?.isEnabled == false)

        let updating = try #require(
            WorktreeEmptyState(worktree: startable, reached: true, busy: .updatingFlow))
        #expect(updating == .askAndStartFlow(.disabled(canAsk: true)))
        #expect(updating.canAsk)
        #expect(updating.startFlow?.isEnabled == false)

        let closing = try #require(
            WorktreeEmptyState(worktree: startable, reached: true, busy: .closing))
        #expect(closing == .askAndStartFlow(.disabled(canAsk: false)))
        #expect(!closing.canAsk)
        #expect(closing.startFlow?.isEnabled == false)

        let updatingActiveFlow = try #require(
            WorktreeEmptyState(worktree: running, reached: true, busy: .updatingFlow))
        #expect(updatingActiveFlow == .askOnly(canAsk: true))
        #expect(updatingActiveFlow.canAsk)
        #expect(updatingActiveFlow.startFlow == nil)

        let closingOffline = try #require(
            WorktreeEmptyState(worktree: running, reached: false, busy: .closing))
        #expect(closingOffline == .askOnly(canAsk: false))
        #expect(!closingOffline.canAsk)
        #expect(closingOffline.startFlow == nil)
    }

    @Test func mapsStartFlowChoicesToProjectFlowActions() {
        switch StartFlowChoice.auto.action {
        case .start(let interactive, let landHold):
            #expect(!interactive)
            #expect(landHold == .unheld)
        case .startHeld, .control, .editHold, .clearHold, .moveFlow, .clearStartAfter:
            Issue.record("auto choice must map to .start(interactive: false, landHold: .unheld)")
        }

        switch StartFlowChoice.interactive.action {
        case .start(let interactive, let landHold):
            #expect(interactive)
            #expect(landHold == .unheld)
        case .startHeld, .control, .editHold, .clearHold, .moveFlow, .clearStartAfter:
            Issue.record(
                "interactive choice must map to .start(interactive: true, landHold: .unheld)")
        }

        switch StartFlowChoice.held.action {
        case .startHeld:
            break
        case .start, .control, .editHold, .clearHold, .moveFlow, .clearStartAfter:
            Issue.record("held choice must map to .startHeld")
        }
    }

    private func makeWorktree(id: UInt64, flow: WorktreeFlow) -> Worktree {
        Worktree(
            id: id,
            name: "wt-\(id)",
            renamed: false,
            folder: "/tmp/wt-\(id)",
            checkout: nil,
            seen: .working,
            views: [],
            flow: flow,
            tally: Tally(waiting: 0, dots: 0, busy: 0))
    }
}

@MainActor
struct ProjectViewStateTests {
    private let seat = ProjectSeat(machine: "mac", project: 7)

    @Test func resolvesUnkeptListingFailuresAcrossReachabilityStates() {
        let reached = makeMachine("mac", reached: .reached, held: .unkept(why: "daemon failed"))
        let reaching = makeMachine("mac", reached: .reaching, held: .unkept(why: "daemon failed"))
        let offline = makeMachine(
            "mac",
            reached: .unreached(why: Explained("offline"), since: nil),
            held: .unkept(why: "daemon failed"))

        for machine in [reached, reaching, offline] {
            let state = ProjectViewState(project: nil, machine: machine, seat: seat)
            guard case .listingFailed(let why, let failedMachine) = state else {
                Issue.record("Expected a listing failure")
                continue
            }
            #expect(why == "daemon failed")
            #expect(sameMachines([failedMachine], [machine]))
            #expect(state.statusAnnouncement == Spoken.error("daemon failed"))
        }
    }

    @Test func resolvesOfflineAndConnectingHostsWithoutFallbackNotice() {
        let offline = Reached.unreached(why: Explained("offline"), since: nil)
        let offlineUntold = makeMachine("mac", reached: offline, held: .untold)
        let offlineKept = makeMachine("mac", reached: offline, held: .kept(projects: []))
        let reachingUntold = makeMachine("mac", reached: .reaching, held: .untold)
        let reachingKept = makeMachine("mac", reached: .reaching, held: .kept(projects: []))

        for machine in [offlineUntold, offlineKept, reachingUntold, reachingKept] {
            let state = ProjectViewState(project: nil, machine: machine, seat: seat)
            guard case .away = state else {
                Issue.record("Expected an away state")
                continue
            }
            #expect(state.statusAnnouncement == nil)
        }
    }

    @Test func resolvesReachedUntoldHostToProjectListUnavailableWithHostRefresh() {
        let machine = makeMachine("mac", via: "relay", reached: .reached, held: .untold)
        let state = ProjectViewState(project: nil, machine: machine, seat: seat)

        guard case .unavailable(let content) = state else {
            Issue.record("Expected a refreshable notice")
            return
        }
        #expect(content.title == "Project list unavailable")
        #expect(content.systemImage == "folder.badge.questionmark")
        #expect(content.description == "mac didn’t send a project list.")
        #expect(content.refreshTarget == .host(via: "relay"))
        #expect(state.statusAnnouncement == Spoken("Project list unavailable", .high))
    }

    @Test func resolvesReachedKeptHostMissingProjectToProjectUnavailableWithHostRefresh() {
        let unavailable = copyText(key: .projectUnavailable)
        let machine = makeMachine("mac", via: "relay", reached: .reached, held: .kept(projects: []))
        let state = ProjectViewState(project: nil, machine: machine, seat: seat)

        guard case .unavailable(let content) = state else {
            Issue.record("Expected a refreshable notice")
            return
        }
        #expect(content.title == unavailable.summary)
        #expect(content.systemImage == "folder.badge.questionmark")
        #expect(content.description == "Lune can’t find this project on mac. \(unavailable.hint)")
        #expect(content.refreshTarget == .host(via: "relay"))
        #expect(state.statusAnnouncement == Spoken(unavailable.summary, .high))
    }

    @Test func resolvesMissingMachineToMachineUnavailableWithGlobalRefresh() {
        let state = ProjectViewState(project: nil, machine: nil, seat: seat)

        guard case .unavailable(let content) = state else {
            Issue.record("Expected a refreshable notice")
            return
        }
        #expect(content.title == "mac is unavailable")
        #expect(content.systemImage == "desktopcomputer.trianglebadge.exclamationmark")
        #expect(
            content.description
                == "The phone no longer shows mac. Refresh to check connected machines.")
        #expect(content.refreshTarget == .all)
        #expect(state.statusAnnouncement == Spoken(content.title, .high))
    }

    private func makeMachine(
        _ name: String,
        via: String? = nil,
        reached: Reached,
        held: Held
    ) -> Machine {
        let routeHost = via ?? name
        return Machine(
            name: name,
            at: At(via: routeHost, on: via == nil ? nil : name),
            reached: reached,
            mainOrchestrator: nil,
            held: held,
            tally: Tally(waiting: 0, dots: 0, busy: 0))
    }
}
