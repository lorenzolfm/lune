import Foundation
import LunePhone

@testable import Lune

struct ViewEqualityDiffFixtures {
    let base: Model
    let variants: [Model]
    let unvariedFields: [String]
}

private struct ViewEqualityBase {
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

    func model(view: LuneView) -> Model {
        model(worktree: mutated(worktree) { $0.views = [view] })
    }
}

private func mutated<Value>(_ base: Value, _ mutate: (inout Value) -> Void) -> Value {
    var copy = base
    mutate(&copy)
    return copy
}

private func unvariedFields<Value>(of base: Value, across variants: [Value]) -> [String] {
    func fields(_ value: Value) -> [String: String] {
        var fields: [String: String] = [:]
        for case (let label?, let field) in Mirror(reflecting: value).children {
            fields[label] = String(reflecting: field)
        }
        return fields
    }
    let varied = variants.map(fields)
    return fields(base)
        .filter { label, field in varied.allSatisfy { $0[label] == field } }
        .map { "\(Value.self).\($0.key)" }
}

private func foundVariants(of base: LuneView) -> [LuneView] {
    let founds: [Found] = [
        .key(key: sampleTerminalKey(machine: "mac", id: 1, made: 200)),
        .key(key: sampleTerminalKey(machine: "linux", id: 1, made: 100)),
        .lost,
        .looking,
        .sleeping(harness: .claudeCode),
        .sleeping(harness: .codex),
        .unread(why: "err-a"),
        .unread(why: "err-b"),
        .untold,
    ]
    return founds.map { found in mutated(base) { $0.found = found } }
}

private func viewVariants(of base: LuneView) -> [LuneView] {
    foundVariants(of: base) + [
        mutated(base) { $0.id = 99 },
        mutated(base) { $0.name = "other" },
        mutated(base) { $0.topic = "changed" },
        mutated(base) { $0.command = "zsh" },
        mutated(base) { $0.folder = "/tmp/other" },
        mutated(base) { $0.stamp = Stamp(mark: .busy, since: nil) },
        mutated(base) {
            $0.orchestrator = Orchestrator(role: .project, pacing: true, lastPass: nil)
        },
        mutated(base) { $0.shipLog = true },
    ]
}

private func worktreeVariants(of base: Worktree) -> [Worktree] {
    [
        mutated(base) { $0.id = 99 },
        mutated(base) { $0.name = "other" },
        mutated(base) { $0.renamed = true },
        mutated(base) { $0.folder = "/tmp/other" },
        mutated(base) { $0.checkout = Checkout(branch: "feat", rebasing: false) },
        mutated(base) { $0.seen = .merged },
        mutated(base) { $0.views = [] },
        mutated(base) { $0.flow = .unread(why: "boom") },
        mutated(base) { $0.tally = Tally(waiting: 1, dots: 0, busy: 0) },
    ]
}

private func orchestratorVariants(of base: PinnedOrchestrator) -> [PinnedOrchestrator] {
    [
        mutated(base) { $0.project = sampleProjectTag(id: 9, name: "other") },
        mutated(base) { $0.worktree = 99 },
        mutated(base) { $0.worktreeName = "other" },
        mutated(base) { $0.view.name = "orch-diff" },
    ]
}

private func modelWithoutOrchestrators(from base: ViewEqualityBase) -> Model {
    let machine = sampleMachine(
        name: "mac",
        projects: [sampleProject(id: 1, name: "clone", worktrees: [base.worktree])],
        mainOrchestrator: nil)
    return Model(machines: [machine], inbox: [], flows: [], needs: [], subscriptions: [])
}

func makeViewEqualityDiffFixtures() -> ViewEqualityDiffFixtures {
    let view = sampleView(
        id: 1, found: .key(key: sampleTerminalKey(machine: "mac", id: 1, made: 100)))
    let base = ViewEqualityBase(
        view: view,
        worktree: sampleWorktree(id: 10, name: "wt", views: [view]),
        folderWorktree: sampleWorktree(id: 20, name: "dir", views: [view]),
        orchestrator: samplePinnedOrchestrator(view: view))
    let views = viewVariants(of: base.view)
    let worktrees = worktreeVariants(of: base.worktree)
    let orchestrators = orchestratorVariants(of: base.orchestrator)
    let folderDiff = mutated(base.folderWorktree) { $0.views[0].name = "folder-diff" }
    let variants =
        views.map { base.model(view: $0) }
        + worktrees.map { base.model(worktree: $0) }
        + orchestrators.map { base.model(projectOrch: $0) }
        + orchestrators.map { base.model(mainOrch: $0) }
        + [base.model(folderWorktree: folderDiff), modelWithoutOrchestrators(from: base)]
    return ViewEqualityDiffFixtures(
        base: base.model(),
        variants: variants,
        unvariedFields: unvariedFields(of: base.view, across: views)
            + unvariedFields(of: base.worktree, across: worktrees)
            + unvariedFields(of: base.orchestrator, across: orchestrators))
}
