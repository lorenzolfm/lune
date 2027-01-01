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

    @Test func watchedHostResolvesDirectRelayedAndMissingMachines() async throws {
        let refused = Reached.unreached(why: Explained("refused"), since: nil)
        let direct = emptyMachine("mac", reached: refused)
        let relayed = Machine(
            name: "vps", at: At(via: "hub", on: "vps"), reached: refused,
            mainOrchestrator: nil, held: .untold, tally: Tally(waiting: 0, dots: 0, busy: 0))
        try await withLuned(watching: "hub", machines: [direct, relayed]) { luned in
            let mac = FakeTerminalKey(machine: "mac", visitKey: "1")
            let vps = FakeTerminalKey(machine: "vps", visitKey: "2")
            try luned.add("mac")
            #expect(luned.watchedHost(for: mac) == "mac")
            #expect(luned.watchedHost(for: vps) == "hub")
            #expect(luned.watchedHost(for: FakeTerminalKey(machine: "box", visitKey: "3")) == nil)
            luned.remove("hub")
            #expect(luned.watchedHost(for: vps) == nil)
            #expect(luned.watchedHost(for: mac) == "mac")
        }
    }

    @Test func terminalRetryRefreshesOnlyItsHostUnlessTheRouteIsMissing() async throws {
        try await withObservedLuned(host: "mac") { luned, observers in
            try luned.add("linux")
            try #require(observers.value.count == 2)
            for observer in observers.value {
                observer.lost(why: Explained("offline"))
            }
            await waitUntil {
                luned.reaches.allSatisfy {
                    if case .unreached = $0.reached { true } else { false }
                }
            }
            await luned.waitForGather()

            let mac = FakeTerminalKey(machine: "mac", visitKey: "1")
            let targeted = Task { await luned.refreshForRetry(of: mac) }
            await waitUntil { observers.value.count == 3 }
            try #require(observers.value.count == 3)
            observers.value[2].changed(telling: FakeTelling(id: 1))
            await targeted.value
            #expect(luned.reachedRoute(to: mac) == At(via: "mac", on: nil))
            #expect(!luned.isMachineReached("linux"))

            let missing = FakeTerminalKey(machine: "box", visitKey: "2")
            let fallback = Task { await luned.refreshForRetry(of: missing) }
            await waitUntil { observers.value.count == 4 }
            try #require(observers.value.count == 4)
            observers.value[3].changed(telling: FakeTelling(id: 2))
            await fallback.value
            #expect(luned.isMachineReached("linux"))
            #expect(luned.reachedRoute(to: missing) == nil)
        }
    }

    @Test func refreshHostSettlesOnUpdateAndLoss() async throws {
        try await withObservedLuned(host: "mac") { luned, observers in
            observers.value[0].changed(telling: FakeTelling(id: 1))
            await waitUntil { luned.reaches.first?.reached == .reached }

            let reissue = refreshing(luned, via: "mac")
            await waitUntil { observers.value.count == 2 }
            observers.value[1].changed(telling: FakeTelling(id: 1))
            let reissueResult = await reissue.value
            #expect(reissueResult.elapsed < Self.stalled)
            #expect(reissueResult.outcome == .settled)
            #expect(luned.reaches.first?.reached == .reached)
            #expect(luned.isMachineReached("mac"))

            let lost = refreshing(luned, via: "mac")
            await waitUntil { observers.value.count == 3 }
            observers.value[2].lost(why: Explained("offline"))
            let lostResult = await lost.value
            #expect(lostResult.elapsed < Self.stalled)
            #expect(lostResult.outcome == .settled)
            #expect(luned.reaches.first?.reached.isReached == false)
            #expect(!luned.isMachineReached("mac"))

            let restart = refreshing(luned, via: "mac")
            await waitUntil { observers.value.count == 4 }
            #expect(luned.reaches.first?.reached == .reaching)
            observers.value[3].changed(telling: FakeTelling(id: 1))
            let restartResult = await restart.value
            #expect(restartResult.elapsed < Self.stalled)
            #expect(restartResult.outcome == .settled)
            #expect(luned.reaches.first?.reached == .reached)
            #expect(luned.isMachineReached("mac"))
        }
    }

    @Test func refreshHostSettlesOnTimeoutRemoveAndUnwatch() async throws {
        try await withObservedLuned(host: "mac") { luned, observers in
            let timeout: Duration = .milliseconds(30)
            let start = ContinuousClock.now
            let timedOutOutcome = await luned.refreshHost(via: "mac", timeout: timeout)
            let waited = ContinuousClock.now - start
            #expect(waited >= timeout)
            #expect(timedOutOutcome == .settled)

            let removing = refreshing(luned, via: "mac")
            await Task.yield()
            luned.remove("mac")
            #expect(await removing.value.elapsed < Self.stalled)

            try luned.add("linux")
            await waitUntil { observers.value.count == 2 }
            let unwatching = refreshing(luned, via: "linux")
            await Task.yield()
            luned.unwatch()
            let unwatchResult = await unwatching.value
            #expect(unwatchResult.elapsed < Self.stalled)
            #expect(unwatchResult.outcome == .aborted)
            #expect(await luned.refreshHost(via: "linux", timeout: timeout) == .aborted)
        }
    }

    @Test func refreshHostReportsAbortedWhenTaskCancels() async throws {
        try await withObservedLuned(host: "mac") { luned, _ in
            let cancelled = refreshing(luned, via: "mac")
            await Task.yield()
            cancelled.cancel()
            let result = await cancelled.value
            #expect(result.elapsed < Self.stalled)
            #expect(result.outcome == .aborted)
        }
    }

    @Test func refreshHostSettlesForOnlineHostWhileAnotherHostRemainsUnreached() async throws {
        try await withObservedLuned(host: "mac") { luned, observers in
            try luned.add("linux")
            try #require(observers.value.count == 2)
            observers.value[0].changed(telling: FakeTelling(id: 1))
            observers.value[1].lost(why: Explained("offline"))
            await waitUntil {
                guard case .unreached? = luned.directReach(via: "linux") else { return false }
                return luned.directReach(via: "mac") == .reached
            }
            await luned.waitForGather()
            #expect(luned.isMachineReached("mac"))

            let refresh = refreshing(luned, via: "mac")
            await waitUntil { observers.value.count == 3 }
            let observer = try #require(observers.value.last)
            observer.changed(telling: FakeTelling(id: 1))
            let result = await refresh.value

            #expect(result.elapsed < Self.stalled)
            #expect(result.outcome == .settled)
            #expect(luned.isMachineReached("mac"))
            #expect(!luned.isMachineReached("linux"))
            #expect(observers.value.count == 3)
            #expect(await luned.refreshHost(via: "missing", timeout: Self.stalled) == .aborted)
        }
    }

    @Test func newAgentPullJoinsTheHandoffRefresh() async throws {
        try await withObservedLuned(host: "mac") { luned, observers in
            observers.value[0].changed(telling: FakeTelling(id: 1))
            await waitUntil { luned.directReach(via: "mac") == .reached }

            let refresh = NewAgentRefresh()
            let first = try #require(refresh.start(via: "mac", in: luned))
            #expect(refresh.host == "mac")
            #expect(refresh.start(via: "mac", in: luned) == nil)
            await waitUntil { observers.value.count == 2 }
            let observer = try #require(observers.value.last)
            observer.changed(telling: FakeTelling(id: 1))
            await refresh.refreshFromPull(via: "mac", in: luned)

            #expect(refresh.host == nil)
            #expect(!first.isCancelled)
            #expect(observers.value.count == 2)
        }
    }

    @Test func newAgentRouteChangeSupersedesThePreviousRefresh() async throws {
        try await withObservedLuned(host: "relay") { luned, _ in
            try luned.add("mac")
            let refresh = NewAgentRefresh()
            let relay = try #require(refresh.start(via: "relay", in: luned))
            let direct = try #require(refresh.start(via: "mac", in: luned))
            await relay.value
            #expect(relay.isCancelled)
            #expect(refresh.host == "mac")
            #expect(!direct.isCancelled)

            refresh.cancel()
            #expect(refresh.host == nil)
            #expect(direct.isCancelled)
            await direct.value
        }
    }

    @Test func newAgentCancelledPullCannotClearAReplacementRefresh() async throws {
        try await withObservedLuned(host: "mac") { luned, observers in
            observers.value[0].changed(telling: FakeTelling(id: 1))
            await waitUntil { luned.directReach(via: "mac") == .reached }
            let refresh = NewAgentRefresh()
            let pull = Task { await refresh.refreshFromPull(via: "mac", in: luned) }
            await waitUntil { observers.value.count == 2 }
            #expect(refresh.host == "mac")

            pull.cancel()
            let replacement = try #require(refresh.start(via: "mac", in: luned))
            await pull.value
            #expect(refresh.host == "mac")
            #expect(!replacement.isCancelled)
            refresh.cancel()
            await replacement.value
            #expect(refresh.host == nil)
        }
    }

    private func refreshing(
        _ luned: Luned, via host: String
    ) -> Task<(elapsed: Duration, outcome: HostRefreshOutcome), Never> {
        Task {
            let start = ContinuousClock.now
            let outcome = await luned.refreshHost(via: host, timeout: Self.stalled)
            return (ContinuousClock.now - start, outcome)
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
