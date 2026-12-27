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

    @Test func projectListRetryResolvesRecoveryEvenWhenTaskCancels() {
        let target = ListingRetryTarget.projects(machine: "mac")
        let recovered = makeModel([
            makeMachine("mac", held: .kept(projects: []))
        ])

        #expect(
            ListingRetryOutcome.resolve(
                in: recovered, target: target, previousError: "connection refused",
                cancelled: false)
                == Spoken.loadedProjects(on: "mac"))
        #expect(
            ListingRetryOutcome.resolve(
                in: recovered, target: target, previousError: "connection refused",
                cancelled: true)
                == Spoken.loadedProjects(on: "mac"))
    }

    @Test func projectListRetryResolvesFailuresAndSilentCancel() {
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
        let untold = makeModel([
            makeMachine("mac", held: .untold)
        ])

        #expect(
            ListingRetryOutcome.resolve(
                in: sameFailure, target: target, previousError: "connection refused",
                cancelled: false)
                == Spoken.error("connection refused"))
        #expect(
            ListingRetryOutcome.resolve(
                in: changedFailure, target: target, previousError: "connection refused",
                cancelled: false)
                == Spoken.error("timed out"))
        #expect(
            ListingRetryOutcome.resolve(
                in: offlineFailure, target: target, previousError: "connection refused",
                cancelled: false)
                == Spoken.error("connection refused"))
        #expect(
            ListingRetryOutcome.resolve(
                in: sameFailure, target: target, previousError: "connection refused",
                cancelled: true)
                == nil)
        #expect(
            ListingRetryOutcome.resolve(
                in: untold, target: target, previousError: "connection refused",
                cancelled: false)
                == nil)
        #expect(
            ListingRetryOutcome.resolve(
                in: nil, target: target, previousError: "connection refused",
                cancelled: false)
                == nil)
    }

    @Test func worktreeRetryResolvesRecoveryEvenWhenTaskCancels() {
        let seat = ProjectSeat(machine: "mac", project: 7)
        let target = ListingRetryTarget.worktrees(seat)
        let recovered = makeModel([
            makeMachine(
                "mac",
                held: .kept(projects: [
                    sampleProject(id: 7, name: "lune", worktrees: [])
                ]))
        ])

        #expect(
            ListingRetryOutcome.resolve(
                in: recovered, target: target, previousError: "git failed", cancelled: false)
                == Spoken.loadedWorktrees(in: "lune"))
        #expect(
            ListingRetryOutcome.resolve(
                in: recovered, target: target, previousError: "git failed", cancelled: true)
                == Spoken.loadedWorktrees(in: "lune"))
    }

    @Test func worktreeRetryDeduplicatesChangedFailuresAndCancelsSilently() {
        let seat = ProjectSeat(machine: "mac", project: 7)
        let target = ListingRetryTarget.worktrees(seat)
        let sameFailure = makeModel([
            makeMachine(
                "mac",
                held: .kept(projects: [
                    makeProject(
                        id: 7, name: "lune",
                        holds: .clone(worktrees: [], unopened: .unlisted(why: "git failed")))
                ]))
        ])
        let changedFailure = makeModel([
            makeMachine(
                "mac",
                held: .kept(projects: [
                    makeProject(
                        id: 7, name: "lune",
                        holds: .clone(worktrees: [], unopened: .unlisted(why: "permission denied")))
                ]))
        ])
        let missingProject = makeModel([
            makeMachine("mac", held: .kept(projects: []))
        ])

        #expect(
            ListingRetryOutcome.resolve(
                in: sameFailure, target: target, previousError: "git failed", cancelled: false)
                == Spoken.error("git failed"))
        #expect(
            ListingRetryOutcome.resolve(
                in: changedFailure, target: target, previousError: "git failed", cancelled: false)
                == nil)
        #expect(
            ListingRetryOutcome.resolve(
                in: sameFailure, target: target, previousError: "git failed", cancelled: true)
                == nil)
        #expect(
            ListingRetryOutcome.resolve(
                in: missingProject, target: target, previousError: "git failed", cancelled: false)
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

    @Test func repeatedRetryFailureOutcomesDeliverEveryTimeThroughAnnouncementBus() throws {
        var delivered: [Spoken] = []
        let bus = AnnouncementBus(deliver: { delivered.append($0) })
        let seat = ProjectSeat(machine: "mac", project: 7)
        let target = ListingRetryTarget.worktrees(seat)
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
            ListingRetryOutcome.resolve(
                in: failingModel, target: target, previousError: "git failed", cancelled: false))
        bus.post(first)
        let firstCue = bus.cue

        let second = try #require(
            ListingRetryOutcome.resolve(
                in: failingModel, target: target, previousError: "git failed", cancelled: false))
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

    private func makeProject(id: UInt64, name: String, holds: Holds) -> Project {
        Project(
            tag: sampleProjectTag(id: id, name: name),
            dir: "/tmp/\(name)",
            missing: false,
            orchestrator: nil,
            holds: holds,
            tally: Tally(waiting: 0, dots: 0, busy: 0))
    }
}
