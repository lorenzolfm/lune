import Foundation
import LunePhone
import Testing

@testable import Lune

nonisolated private func model(reaching name: String, through route: At, reached: Reached) -> Model
{
    Model(
        machines: [
            Machine(
                name: name, at: route, reached: reached, mainOrchestrator: nil, held: .untold,
                tally: Tally(waiting: 0, dots: 0, busy: 0))
        ],
        inbox: [], flows: [], needs: [], subscriptions: [])
}

@MainActor
struct TerminalRouteTests {
    @Test func aTerminalsRouteFollowsItsOwnMachineThroughABridgeAndAFailover() async throws {
        let suiteName = "lune-tests-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }
        let direct = At(via: "vps", on: nil)
        let bridged = At(via: "mac", on: "vps")
        let away = Reached.unreached(why: Explained("away"), since: nil)
        let next = LockedBox(model(reaching: "vps", through: direct, reached: .reached))
        let luned = Luned(
            defaults: defaults,
            visitsPersistence: VisitsPersistence(write: { _ in }),
            gatherWindow: .milliseconds(1),
            initialVisits: Visits.kept(visits: []),
            gatherCompute: { _ in next.withLock { $0 } })
        let terminal = sampleTerminalKey(machine: "vps", id: 4, made: 999)
        func gather(_ told: Model) async {
            next.withLock { $0 = told }
            luned.saw(terminal)
            await luned.waitForGather()
        }

        #expect(luned.reachedRoute(to: terminal) == nil)
        try luned.add("mac")
        await luned.waitForGather()
        #expect(luned.reachedRoute(to: terminal) == direct)

        await gather(model(reaching: "vps", through: bridged, reached: .reached))
        #expect(luned.reachedRoute(to: terminal) == bridged)

        await gather(model(reaching: "vps", through: bridged, reached: away))
        #expect(luned.reachedRoute(to: terminal) == nil)

        await gather(model(reaching: "vps", through: bridged, reached: .reached))
        #expect(luned.reachedRoute(to: terminal) == bridged)

        await gather(model(reaching: "mac", through: At(via: "mac", on: nil), reached: .reached))
        #expect(luned.reachedRoute(to: terminal) == nil)
    }
}
