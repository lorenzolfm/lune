import Foundation
import LunePhone
import Testing

@testable import Lune

private final class StartStore {
    var value: [(core: Core, observer: Observer)] = []
}

nonisolated private final class ResumeFakeTelling: Telling, @unchecked Sendable {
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
struct ResumeReconnectTests {
    @Test func unwatchedToldWireMapsToReachingWhilePreservingTelling() throws {
        let core = try Core(host: "mac")
        let telling = ResumeFakeTelling(id: 1)
        let unwatched = Reach(
            id: 1, host: "mac",
            wire: .watching(core: core, heard: Heard.told(telling).unwatched))

        #expect(unwatched.reached == .reaching)
        #expect(unwatched.telling === telling)
        let watched = unwatched.watched(known: 1)
        #expect(watched.reached == .reaching)
        #expect(watched.telling === telling)

        let idempotent = Reach(
            id: 2, host: "mac",
            wire: .watching(core: core, heard: Heard.told(telling).unwatched.unwatched))
        #expect(idempotent.reached == .reaching)
        #expect(idempotent.telling === telling)
    }

    @Test func coldStartWatchReusesInitialCoreEvenAfterUnwatchBeforeFirstWatch() async throws {
        try await withObservedLuned(host: "mac", startWatching: false) { luned, starts in
            guard case .watching(let initialCore, _)? = luned.wires.first?.wire else {
                Issue.record("expected initial wire to hold a watching Core")
                return
            }

            luned.unwatch()
            luned.watch()
            await waitUntil { starts.value.count == 1 }

            #expect(starts.value[0].core === initialCore)
            #expect(luned.reaches.first?.reached == .reaching)
        }
    }

    @Test func unwatchMarksHostReachingAndResumeRebuildsCore() async throws {
        try await withObservedLuned(host: "mac", startWatching: true) { luned, starts in
            let telling = ResumeFakeTelling(id: 7)
            starts.value[0].observer.changed(telling: telling)
            await waitUntil { luned.reaches.first?.reached == .reached }
            await luned.waitForGather()
            #expect(luned.machineReaches.first?.reached == .reached)

            let beforeCore = starts.value[0].core
            let beforeID = try #require(luned.wires.first?.id)

            luned.unwatch()
            luned.unwatch()
            await luned.waitForGather()
            #expect(luned.reaches.first?.reached == .reaching)
            #expect(luned.machineReaches.first?.reached == .reaching)
            #expect(luned.wires.first?.telling === telling)

            luned.watch()
            await waitUntil { starts.value.count == 2 }
            await luned.waitForGather()

            #expect(starts.value[1].core !== beforeCore)
            #expect(try #require(luned.wires.first?.id) > beforeID)
            #expect(luned.reaches.first?.reached == .reaching)
            #expect(luned.wires.first?.telling === telling)

            starts.value[1].observer.lost(why: Explained("network switched"))
            await waitUntil {
                if case .unreached? = luned.reaches.first?.reached { return true }
                return false
            }
            guard case .unreached(_, let since)? = luned.reaches.first?.reached else {
                Issue.record("expected host to become unreached after resume loss")
                return
            }
            #expect(since != nil)
            #expect(luned.wires.first?.telling === telling)

            let lostCore = starts.value[1].core
            luned.unwatch()
            luned.watch()
            await waitUntil { starts.value.count == 3 }
            #expect(starts.value[2].core !== lostCore)
            #expect(luned.reaches.first?.reached == .reaching)
            #expect(luned.wires.first?.telling === telling)
        }
    }

    private func withObservedLuned(
        host: String,
        startWatching: Bool,
        _ body: (Luned, StartStore) async throws -> Void
    ) async throws {
        let suiteName = "lune-tests-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }
        let starts = StartStore()
        let luned = Luned(
            defaults: defaults,
            visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
            gatherWindow: .milliseconds(10),
            initialVisits: Visits.kept(visits: []),
            gatherCompute: { input in
                Model(
                    machines: input.watched.map { emptyMachine($0.luned, reached: $0.reached) },
                    inbox: [], flows: [], needs: [], subscriptions: [])
            },
            startWatch: { core, observer in starts.value.append((core: core, observer: observer)) })
        try luned.add(host)
        if startWatching {
            luned.watch()
            await waitUntil { starts.value.count == 1 }
        }
        defer { luned.unwatch() }
        try await body(luned, starts)
    }

    private func waitUntil(_ condition: () -> Bool) async {
        for _ in 0..<100 where !condition() {
            await Task.yield()
        }
        #expect(condition())
    }
}
