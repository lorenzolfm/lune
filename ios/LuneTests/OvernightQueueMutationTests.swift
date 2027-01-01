import LunePhone
import SwiftUI
import Testing

@testable import Lune

extension OvernightQueueTests {
    @Test func coordinatorRejectsRemoveAndPruneWhenHostIsOffline() async throws {
        let offline = Reached.unreached(why: Explained("offline"), since: nil)
        try await withLuned(
            watching: "other", machines: [emptyMachine("nixos", reached: offline)]
        ) { luned in
            let coordinator = OvernightQueueCoordinator()
            var failures: [String] = []
            var sensory: [SensoryFeedback] = []
            let feedback = FlowControlFeedback(
                announcements: AnnouncementBus(),
                onSensory: { sensory.append($0) },
                onFailure: { failures.append($0) }
            )
            let remove = coordinator.remove(
                order(.queued), on: "nixos", in: luned, feedback: feedback)
            let prune = coordinator.prune(on: "nixos", in: luned, feedback: feedback)

            #expect(remove == nil)
            #expect(prune == nil)
            #expect(failures.count == 2)
            #expect(failures.allSatisfy { $0.contains("nixos is offline") })
            #expect(sensory == [.error, .error])
            #expect(coordinator.busyOrders.isEmpty)
            #expect(coordinator.pruningMachines.isEmpty)
            #expect(coordinator.errors["nixos"] == nil)
        }
    }

    @Test func coordinatorFiresWarningHapticWhenStartingRemoveAndPrune() async throws {
        try await withLuned(
            watching: "other", machines: [emptyMachine("nixos", reached: .reached)]
        ) { luned in
            let coordinator = OvernightQueueCoordinator()
            var sensory: [SensoryFeedback] = []
            let feedback = FlowControlFeedback(
                announcements: AnnouncementBus(deliver: { _ in }),
                onSensory: { sensory.append($0) },
                onFailure: { _ in }
            )
            let queued = order(.queued)
            let starting = coordinator.remove(
                order(.starting), on: "nixos", in: luned, feedback: feedback)
            #expect(starting == nil)
            #expect(sensory.isEmpty)

            let remove = try #require(
                coordinator.remove(queued, on: "nixos", in: luned, feedback: feedback))
            #expect(sensory == [.warning])
            let duplicateRemove = coordinator.remove(
                queued, on: "nixos", in: luned, feedback: feedback)
            #expect(duplicateRemove == nil)
            #expect(sensory == [.warning])
            await remove.value
            #expect(sensory == [.warning, .error])
            #expect(coordinator.busyOrders.isEmpty)

            sensory.removeAll()
            let prune = try #require(
                coordinator.prune(on: "nixos", in: luned, feedback: feedback))
            #expect(sensory == [.warning])
            let duplicatePrune = coordinator.prune(on: "nixos", in: luned, feedback: feedback)
            #expect(duplicatePrune == nil)
            #expect(sensory == [.warning])
            await prune.value
            #expect(sensory == [.warning, .error])
            #expect(coordinator.pruningMachines.isEmpty)
        }
    }
}
