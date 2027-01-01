import Foundation
import LunePhone
import Testing

@testable import Lune

extension Model {
    nonisolated init(
        machines: [Machine],
        inbox: [Agent],
        flows: [FlowEntry],
        needs: [Need],
        subscriptions: [Subscription]
    ) {
        self.init(
            machines: machines,
            inbox: inbox,
            flows: flows,
            needs: needs,
            subscriptions: subscriptions,
            launchWarnings: []
        )
    }
}

nonisolated func emptyMachine(_ name: String, reached: Reached) -> Machine {
    Machine(
        name: name, at: At(via: name, on: nil), reached: reached,
        mainOrchestrator: nil, held: .kept(projects: []),
        tally: Tally(waiting: 0, dots: 0, busy: 0))
}

func withLuned(
    watching host: String, machines: [Machine], flows: [FlowEntry] = [],
    _ body: (Luned) async throws -> Void
) async throws {
    let suiteName = "lune-tests-\(UUID().uuidString)"
    let defaults = try #require(UserDefaults(suiteName: suiteName))
    defer { defaults.removePersistentDomain(forName: suiteName) }
    let model = Model(
        machines: machines, inbox: [], flows: flows, needs: [], subscriptions: [])
    let luned = Luned(
        defaults: defaults,
        visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
        gatherWindow: .milliseconds(10),
        initialVisits: Visits.kept(visits: []),
        gatherCompute: { _ in model })
    try luned.add(host)
    await luned.waitForGather()
    try await body(luned)
}
