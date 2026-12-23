import Foundation
import LunePhone

@testable import Lune

private struct ViewEqualityBase {
    let key: FakeTerminalKey
    let view: LuneView
    let worktree: Worktree
    let folderWorktree: Worktree
    let orchestrator: PinnedOrchestrator

    func model(
        worktree: Worktree? = nil,
        folderWorktree: Worktree? = nil,
        projectOrch: PinnedOrchestrator? = nil,
        mainOrch: PinnedOrchestrator? = nil
    ) -> Model {
        let cloneProject = sampleProject(
            id: 1,
            name: "clone",
            worktrees: [worktree ?? self.worktree],
            orchestrator: projectOrch ?? orchestrator)
        let folderProject = sampleProject(
            id: 2,
            name: "folder",
            worktrees: [],
            folderWorktree: folderWorktree ?? self.folderWorktree)
        return Model(
            machines: [
                sampleMachine(
                    name: "mac",
                    projects: [cloneProject, folderProject],
                    mainOrchestrator: mainOrch ?? orchestrator)
            ],
            inbox: [],
            flows: [],
            needs: [],
            subscriptions: [])
    }
}

private func mutateView(_ base: LuneView, _ mutate: (inout LuneView) -> Void) -> LuneView {
    var copy = base
    mutate(&copy)
    return copy
}

private func mutateWorktree(_ base: Worktree, _ mutate: (inout Worktree) -> Void) -> Worktree {
    var copy = base
    mutate(&copy)
    return copy
}

private func mutateOrch(
    _ base: PinnedOrchestrator, _ mutate: (inout PinnedOrchestrator) -> Void
) -> PinnedOrchestrator {
    var copy = base
    mutate(&copy)
    return copy
}

private func foundDiffModels(from base: ViewEqualityBase) -> [Model] {
    let otherKey = FakeTerminalKey(machine: "mac", visitKey: "1-200")
    let otherMachine = FakeTerminalKey(machine: "linux", visitKey: "1-100")
    let founds: [Found] = [
        .key(key: otherKey),
        .key(key: otherMachine),
        .lost,
        .looking,
        .sleeping(harness: .claudeCode),
        .sleeping(harness: .codex),
        .unread(why: "err-a"),
        .unread(why: "err-b"),
        .untold,
    ]
    return founds.map { found in
        let view = mutateView(base.view) { $0.found = found }
        return base.model(worktree: mutateWorktree(base.worktree) { $0.views = [view] })
    }
}

private func viewFieldDiffModels(from base: ViewEqualityBase) -> [Model] {
    let views: [LuneView] = [
        mutateView(base.view) { $0.id = 99 },
        mutateView(base.view) { $0.name = "other" },
        mutateView(base.view) { $0.topic = "changed" },
        mutateView(base.view) { $0.command = "zsh" },
        mutateView(base.view) { $0.folder = "/tmp/other" },
        mutateView(base.view) { $0.stamp = Stamp(mark: .busy, since: nil) },
        mutateView(base.view) {
            $0.orchestrator = Orchestrator(role: .project, pacing: true, lastPass: nil)
        },
        mutateView(base.view) { $0.shipLog = true },
    ]
    return views.map { view in
        base.model(worktree: mutateWorktree(base.worktree) { $0.views = [view] })
    }
}

private func worktreeFieldDiffModels(from base: ViewEqualityBase) -> [Model] {
    let worktrees: [Worktree] = [
        mutateWorktree(base.worktree) { $0.id = 99 },
        mutateWorktree(base.worktree) { $0.name = "other" },
        mutateWorktree(base.worktree) { $0.renamed = true },
        mutateWorktree(base.worktree) { $0.folder = "/tmp/other" },
        mutateWorktree(base.worktree) {
            $0.checkout = Checkout(branch: "feat", rebasing: false)
        },
        mutateWorktree(base.worktree) { $0.seen = .merged },
        mutateWorktree(base.worktree) { $0.views = [] },
        mutateWorktree(base.worktree) { $0.flow = .unread(why: "boom") },
        mutateWorktree(base.worktree) { $0.tally = Tally(waiting: 1, dots: 0, busy: 0) },
    ]
    var models = worktrees.map { base.model(worktree: $0) }
    let folderDiff = mutateWorktree(base.folderWorktree) {
        $0.views = [mutateView(base.view) { $0.name = "folder-diff" }]
    }
    models.append(base.model(folderWorktree: folderDiff))
    return models
}

private func orchestratorFieldDiffModels(from base: ViewEqualityBase) -> [Model] {
    let orchs: [PinnedOrchestrator] = [
        mutateOrch(base.orchestrator) { $0.project = sampleProjectTag(id: 9, name: "other") },
        mutateOrch(base.orchestrator) { $0.worktree = 99 },
        mutateOrch(base.orchestrator) { $0.worktreeName = "other" },
        mutateOrch(base.orchestrator) { $0.view = mutateView(base.view) { $0.name = "orch-diff" } },
    ]
    var models = orchs.map { base.model(projectOrch: $0) }
    models.append(contentsOf: orchs.map { base.model(mainOrch: $0) })
    let noOrchMachine = sampleMachine(
        name: "mac",
        projects: [sampleProject(id: 1, name: "clone", worktrees: [base.worktree])],
        mainOrchestrator: nil)
    models.append(
        Model(machines: [noOrchMachine], inbox: [], flows: [], needs: [], subscriptions: []))
    return models
}

func makeViewEqualityDiffFixtures() -> (base: Model, variants: [Model]) {
    let key = FakeTerminalKey(machine: "mac", visitKey: "1-100")
    let view = sampleView(id: 1, found: .key(key: key))
    let worktree = sampleWorktree(id: 10, name: "wt", views: [view])
    let folderWorktree = sampleWorktree(id: 20, name: "dir", views: [view])
    let orchestrator = samplePinnedOrchestrator(view: view)
    let base = ViewEqualityBase(
        key: key,
        view: view,
        worktree: worktree,
        folderWorktree: folderWorktree,
        orchestrator: orchestrator)
    let variants =
        foundDiffModels(from: base)
        + viewFieldDiffModels(from: base)
        + worktreeFieldDiffModels(from: base)
        + orchestratorFieldDiffModels(from: base)
    return (base.model(), variants)
}
