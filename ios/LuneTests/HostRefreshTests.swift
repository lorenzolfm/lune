import Foundation
import LunePhone
import Testing

@testable import Lune

private final class ObserverStore {
    var value: [Observer] = []
}

nonisolated private final class FakeTelling: Telling, @unchecked Sendable {
    private let machineID: UInt64?

    init(id: UInt64? = nil) {
        self.machineID = id
        super.init(noHandle: .init())
    }

    required init(unsafeFromHandle handle: UInt64) {
        self.machineID = nil
        super.init(unsafeFromHandle: handle)
    }

    override func id() -> UInt64? { machineID }
}

@MainActor
struct HostRefreshTests {
    private static let stalled: Duration = .seconds(10)

    @Test func refreshHostSettlesOnUpdateAndLoss() async throws {
        try await withObservedLuned(host: "mac") { luned, observers in
            observers.value[0].changed(telling: FakeTelling(id: 1))
            await waitUntil { luned.reaches.first?.reached == .reached }

            let reissue = refreshing(luned, via: "mac")
            await waitUntil { observers.value.count == 2 }
            observers.value[1].changed(telling: FakeTelling(id: 1))
            #expect(await reissue.value < Self.stalled)
            #expect(luned.reaches.first?.reached == .reached)
            #expect(luned.isMachineReached("mac"))

            let lost = refreshing(luned, via: "mac")
            await waitUntil { observers.value.count == 3 }
            observers.value[2].lost(why: Explained("offline"))
            #expect(await lost.value < Self.stalled)
            #expect(luned.reaches.first?.reached.isReached == false)
            #expect(!luned.isMachineReached("mac"))

            let restart = refreshing(luned, via: "mac")
            await waitUntil { observers.value.count == 4 }
            #expect(luned.reaches.first?.reached == .reaching)
            observers.value[3].changed(telling: FakeTelling(id: 1))
            #expect(await restart.value < Self.stalled)
            #expect(luned.reaches.first?.reached == .reached)
            #expect(luned.isMachineReached("mac"))
        }
    }

    @Test func refreshHostSettlesOnTimeoutRemoveAndUnwatch() async throws {
        try await withObservedLuned(host: "mac") { luned, observers in
            let timeout: Duration = .milliseconds(30)
            let waited = await ContinuousClock().measure {
                await luned.refreshHost(via: "mac", timeout: timeout)
            }
            #expect(waited >= timeout)

            let removing = refreshing(luned, via: "mac")
            await Task.yield()
            luned.remove("mac")
            #expect(await removing.value < Self.stalled)

            try luned.add("linux")
            await waitUntil { observers.value.count == 2 }
            let unwatching = refreshing(luned, via: "linux")
            await Task.yield()
            luned.unwatch()
            #expect(await unwatching.value < Self.stalled)
        }
    }

    private func refreshing(_ luned: Luned, via host: String) -> Task<Duration, Never> {
        Task {
            await ContinuousClock().measure {
                await luned.refreshHost(via: host, timeout: Self.stalled)
            }
        }
    }

    private func withObservedLuned(
        host: String,
        _ body: (Luned, ObserverStore) async throws -> Void
    ) async throws {
        let suiteName = "lune-tests-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }
        let observers = ObserverStore()
        let luned = Luned(
            defaults: defaults,
            visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
            gatherWindow: .milliseconds(10),
            initialVisits: FakeVisits(),
            gatherCompute: { input in
                Model(
                    machines: input.watched.map { emptyMachine($0.luned, reached: $0.reached) },
                    inbox: [], flows: [], needs: [], subscriptions: [])
            },
            startWatch: { _, observer in observers.value.append(observer) })
        try luned.add(host)
        luned.watch()
        defer { luned.unwatch() }
        await waitUntil { observers.value.count == 1 }
        try await body(luned, observers)
    }

    private func waitUntil(_ condition: () -> Bool) async {
        for _ in 0..<100 where !condition() {
            await Task.yield()
        }
        #expect(condition())
    }
}
