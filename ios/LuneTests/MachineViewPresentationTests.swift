import Foundation
import LunePhone
import SwiftUI
import Testing

@testable import Lune

@MainActor
struct MachineViewPresentationTests {
    private var offline: Reached {
        .unreached(why: Explained("offline"), since: nil)
    }

    @Test func inlineRetryFiresLightImpactBeforeReconnectingDirectUnreachedHost() {
        let words = ReachWords(reached: offline, via: "mac")
        let sensory = SensoryBus()
        var reconnected: [String] = []
        var feedbackDuringReconnect: SensoryFeedback?

        let triggered = words.triggerInlineRetry(
            directReach: offline,
            sensory: sensory
        ) { host in
            feedbackDuringReconnect = sensory.cue.feedback
            reconnected.append(host)
        }

        #expect(triggered)
        #expect(feedbackDuringReconnect == .impact(weight: .light))
        #expect(sensory.cue.feedback == .impact(weight: .light))
        #expect(reconnected == ["mac"])
    }

    @Test func inlineRetryEmitsNoHapticWhenSuppressedOrNotDirectlyUnreached() {
        let cases: [(ReachWords, Reached?)] = [
            (ReachWords(reached: offline, via: "mac", showsRetry: false), offline),
            (ReachWords(reached: offline, via: "hub"), .reached),
            (ReachWords(reached: offline, via: "hub"), .reaching),
            (ReachWords(reached: offline, via: "hub"), nil),
            (ReachWords(reached: .reaching, via: "mac"), offline),
            (ReachWords(reached: .reached, via: "mac"), offline),
        ]

        for (words, directReach) in cases {
            let sensory = SensoryBus()
            var reconnected: [String] = []
            let triggered = words.triggerInlineRetry(
                directReach: directReach,
                sensory: sensory
            ) { host in
                reconnected.append(host)
            }

            #expect(!triggered)
            #expect(sensory.cue == SensoryCue())
            #expect(reconnected.isEmpty)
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

    @Test func dragReorderEmitsNoHapticWhenDroppedAtOriginalIndex() async throws {
        try await withLuned(watching: "mac", machines: []) { luned in
            try luned.add("linux")
            let sensory = SensoryBus()
            var posted: [Spoken] = []
            let announcements = AnnouncementBus(deliver: { posted.append($0) })
            let reorder = MachineReorder(
                luned: luned, sensory: sensory, announcements: announcements)

            let moved = reorder.move(fromOffsets: IndexSet(integer: 0), toOffset: 0)

            #expect(!moved)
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
}
