import Foundation
import LunePhone
import SwiftUI
import Testing

@testable import Lune

private final class RetryObserverStore {
    var value: [Observer] = []
}

nonisolated private final class RetryFakeTelling: Telling, @unchecked Sendable {
    init() {
        super.init(noHandle: .init())
    }

    required init(unsafeFromHandle handle: UInt64) {
        super.init(unsafeFromHandle: handle)
    }

    override func id() -> UInt64? { nil }
}

@MainActor
struct MachineViewPresentationTests {
    private var offline: Reached {
        .unreached(why: Explained("offline"), since: nil)
    }

    @Test func inlineRetryReconnectsDirectUnreachedHostOnceAndSkipsStaleRepeatTap() async throws {
        try await withObservedLuned(hosts: ["mac"]) { luned, observers in
            observers.value[0].lost(why: Explained("offline"))
            await waitUntil {
                if case .unreached? = luned.directReach(via: "mac") { return true }
                return false
            }

            let words = ReachWords(reached: offline, via: "mac")
            let sensory = SensoryBus()

            #expect(words.triggerInlineRetry(using: luned, sensory: sensory))
            let afterFirst = sensory.cue
            #expect(afterFirst.feedback == .impact(weight: .light))
            #expect(luned.directReach(via: "mac") == .reaching)
            #expect(observers.value.count == 2)

            #expect(!words.triggerInlineRetry(using: luned, sensory: sensory))
            #expect(sensory.cue == afterFirst)
            #expect(observers.value.count == 2)
        }
    }

    @Test func inlineRetryEmitsNoHapticWhenNotWatching() async throws {
        try await withObservedLuned(hosts: ["mac"]) { luned, observers in
            observers.value[0].lost(why: Explained("offline"))
            await waitUntil {
                if case .unreached? = luned.directReach(via: "mac") { return true }
                return false
            }

            luned.unwatch()
            let words = ReachWords(reached: offline, via: "mac")
            let sensory = SensoryBus()

            #expect(!words.triggerInlineRetry(using: luned, sensory: sensory))
            #expect(sensory.cue == SensoryCue())
            #expect(observers.value.count == 1)
        }
    }

    @Test func inlineRetryEmitsNoHapticWhenSuppressedOrNotDirectlyUnreached() async throws {
        try await withObservedLuned(hosts: ["mac", "hub", "slow"]) { luned, observers in
            observers.value[0].lost(why: Explained("offline"))
            observers.value[1].changed(telling: RetryFakeTelling())
            await waitUntil {
                if case .unreached? = luned.directReach(via: "mac"),
                    luned.directReach(via: "hub") == .reached,
                    luned.directReach(via: "slow") == .reaching
                {
                    return true
                }
                return false
            }

            let cases: [ReachWords] = [
                ReachWords(reached: offline, via: "mac", showsRetry: false),
                ReachWords(reached: offline, via: "hub"),
                ReachWords(reached: offline, via: "slow"),
                ReachWords(reached: offline, via: "missing"),
                ReachWords(reached: .reaching, via: "mac"),
                ReachWords(reached: .reached, via: "mac"),
            ]

            let countBefore = observers.value.count
            for words in cases {
                let sensory = SensoryBus()
                #expect(!words.triggerInlineRetry(using: luned, sensory: sensory))
                #expect(sensory.cue == SensoryCue())
                #expect(observers.value.count == countBefore)
            }
        }
    }

    @Test func dragReorderFiresSelectionHapticWhenOrderChanges() async throws {
        try await withLuned(watching: "mac", machines: []) { luned in
            try luned.add("linux")
            try luned.add("box")
            let sensory = SensoryBus()
            var posted: [Spoken] = []
            let announcements = AnnouncementBus(deliver: { posted.append($0) })
            let reorder = MachineReorder(
                luned: luned, sensory: sensory, announcements: announcements)

            let moved = reorder.move(fromOffsets: IndexSet(integer: 0), toOffset: 2)

            #expect(moved)
            #expect(luned.hosts == ["linux", "mac", "box"])
            #expect(sensory.cue.feedback == .selection)
            #expect(posted == [Spoken.movedMachine("mac", to: 2, of: 3)])
        }
    }

    @Test func dragReorderEmitsNoHapticOnNoOpOrOutOfBoundsMove() async throws {
        try await withLuned(watching: "mac", machines: []) { luned in
            try luned.add("linux")
            let sensory = SensoryBus()
            var posted: [Spoken] = []
            let announcements = AnnouncementBus(deliver: { posted.append($0) })
            let reorder = MachineReorder(
                luned: luned, sensory: sensory, announcements: announcements)

            #expect(!reorder.move(fromOffsets: IndexSet(integer: 0), toOffset: 0))
            #expect(!reorder.move(fromOffsets: IndexSet(integer: 0), toOffset: 1))
            #expect(!reorder.move(fromOffsets: IndexSet(), toOffset: 0))
            #expect(!reorder.move(fromOffsets: IndexSet(integer: 2), toOffset: 0))
            #expect(!reorder.move(fromOffsets: IndexSet(integer: 0), toOffset: -1))
            #expect(!reorder.move(fromOffsets: IndexSet(integer: 0), toOffset: 3))
            #expect(luned.hosts == ["mac", "linux"])
            #expect(sensory.cue == SensoryCue())
            #expect(posted.isEmpty)
        }
    }

    @Test func stepReorderFiresSelectionHapticForValidMovesAndSkipsNoOps() async throws {
        try await withLuned(watching: "mac", machines: []) { luned in
            try luned.add("linux")
            let sensory = SensoryBus()
            var posted: [Spoken] = []
            let announcements = AnnouncementBus(deliver: { posted.append($0) })
            let reorder = MachineReorder(
                luned: luned, sensory: sensory, announcements: announcements)

            #expect(!reorder.step("mac", .upward))
            #expect(!reorder.step("linux", .downward))
            #expect(!reorder.step("unknown", .downward))
            #expect(sensory.cue == SensoryCue())
            #expect(posted.isEmpty)

            #expect(reorder.step("mac", .downward))
            let afterDown = sensory.cue
            #expect(luned.hosts == ["linux", "mac"])
            #expect(afterDown.feedback == .selection)
            #expect(posted == [Spoken.movedMachine("mac", to: 2, of: 2)])

            #expect(reorder.step("mac", .upward))
            #expect(luned.hosts == ["mac", "linux"])
            #expect(sensory.cue != afterDown)
            #expect(sensory.cue.feedback == .selection)
            #expect(
                posted == [
                    Spoken.movedMachine("mac", to: 2, of: 2),
                    Spoken.movedMachine("mac", to: 1, of: 2),
                ]
            )
        }
    }

    private func withObservedLuned(
        hosts: [String],
        _ body: (Luned, RetryObserverStore) async throws -> Void
    ) async throws {
        let suiteName = "lune-tests-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }
        let observers = RetryObserverStore()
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
            startWatch: { _, observer in observers.value.append(observer) })
        for host in hosts {
            try luned.add(host)
        }
        luned.watch()
        defer { luned.unwatch() }
        await waitUntil { observers.value.count == hosts.count }
        try await body(luned, observers)
    }

    private func waitUntil(_ condition: () -> Bool) async {
        for _ in 0..<100 where !condition() {
            await Task.yield()
        }
        #expect(condition())
    }
}

extension MachineViewPresentationTests {
    @Test func unreachedPresentationMapsDirectReachStatesForBothRetryModes() {
        let withRetry = ReachWords(reached: offline, via: "mac")
        #expect(withRetry.unreachedPresentation(directReach: offline) == .retryable)
        #expect(withRetry.unreachedPresentation(directReach: .reaching) == .retrying)
        #expect(withRetry.unreachedPresentation(directReach: .reached) == .relayManaged)
        #expect(withRetry.unreachedPresentation(directReach: nil) == .errorOnly)

        let withoutRetry = ReachWords(reached: offline, via: "mac", showsRetry: false)
        #expect(withoutRetry.unreachedPresentation(directReach: offline) == .errorOnly)
        #expect(withoutRetry.unreachedPresentation(directReach: .reaching) == .retrying)
        #expect(withoutRetry.unreachedPresentation(directReach: .reached) == .relayManaged)
        #expect(withoutRetry.unreachedPresentation(directReach: nil) == .errorOnly)
    }

    @Test func unreachedPresentationTransitionsToRetryingAfterRetry() async throws {
        try await withObservedLuned(hosts: ["mac", "banner"]) { luned, observers in
            observers.value[0].lost(why: Explained("offline"))
            observers.value[1].lost(why: Explained("offline"))
            await waitUntil {
                if case .unreached? = luned.directReach(via: "mac"),
                    case .unreached? = luned.directReach(via: "banner")
                {
                    return true
                }
                return false
            }

            let inlineWords = ReachWords(reached: offline, via: "mac")
            #expect(
                inlineWords.unreachedPresentation(directReach: luned.directReach(via: "mac"))
                    == .retryable
            )
            #expect(inlineWords.triggerInlineRetry(using: luned, sensory: SensoryBus()))
            #expect(
                inlineWords.unreachedPresentation(directReach: luned.directReach(via: "mac"))
                    == .retrying
            )

            let bannerWords = ReachWords(reached: offline, via: "banner", showsRetry: false)
            #expect(
                bannerWords.unreachedPresentation(directReach: luned.directReach(via: "banner"))
                    == .errorOnly
            )
            #expect(luned.reconnect("banner"))
            #expect(
                bannerWords.unreachedPresentation(directReach: luned.directReach(via: "banner"))
                    == .retrying
            )
        }
    }
}
