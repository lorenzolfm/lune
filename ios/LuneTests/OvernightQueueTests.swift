import LunePhone
import Testing

@testable import Lune

@MainActor
struct OvernightQueueTests {
    private let limits = OvernightQueueLimits(
        from: "20:00", until: "08:00", freeGib: 20, perBuildGib: 20, minPercent: 10)

    private func entry(
        _ states: [OvernightOrderState], admission: OvernightAdmission? = nil,
        notices: [String] = []
    ) -> OvernightQueueEntry {
        let orders = states.enumerated().map { index, state in
            OvernightOrder(
                issueUrl: "https://github.com/o/r/issues/\(index + 1)", repository: "o/r",
                issueNumber: UInt32(index + 1), night: "2026-06-01", state: state)
        }
        return OvernightQueueEntry(
            machine: "nixos",
            queue: OvernightQueue(
                orders: orders, admission: admission ?? .open(limits: limits), notices: notices))
    }

    @Test func anEmptyQueueLeavesTheEmptyFlowsMessageAlone() {
        #expect(!entry([]).hasContent)
        #expect(entry([]).limits == nil)
        #expect(entry([], notices: ["brief_at ignored"]).hasContent)
        #expect(entry([], admission: .stopped(why: "settings")).hasContent)
        #expect(entry([.queued]).hasContent)
        #expect(entry([.queued]).limits == limits)
    }

    @Test func onlyAnOrderLeftForReviewNeedsYou() {
        #expect(!entry([.queued, .held(why: "low disk"), .starting]).needsYou)
        #expect(entry([.queued, .left(why: "issue closed")]).needsYou)
    }
}
