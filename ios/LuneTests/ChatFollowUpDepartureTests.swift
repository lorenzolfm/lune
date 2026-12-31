import Foundation
import LunePhone
import Testing

@testable import Lune

@MainActor
struct ChatFollowUpDepartureTests {
    @Test func cancelBeforeArrivalReturnsTheDepartingPromptAndKeepsTheCap() async throws {
        var posted: [Spoken] = []
        let bus = AnnouncementBus(deliver: { posted.append($0) })
        let surface = UUID()
        bus.uncover(surface)
        let thread = ChatThread(machine: "mac", harness: .claudeCode)
        var gates: [QueueGatedAsking] = []
        defer {
            thread.cancel()
            for gate in gates {
                gate.stop()
            }
        }

        thread.outbox.typed = "continue"
        thread.send(announcements: bus, surface: surface) { _ in
            let gate = QueueGatedAsking()
            gates.append(gate)
            return gate
        }
        try await waitForQueue { gates.first?.isWaiting == true }
        gates[0].finishArrival()
        try await waitForQueue { gates[0].isStreaming }
        for _ in 1...ChatThread.queueMax {
            thread.outbox.typed = "continue"
            #expect(thread.enqueue())
        }

        gates[0].finishStream()
        try await waitForQueue { gates.count == 2 && gates[1].isWaiting }
        #expect(thread.queued.count == ChatThread.queueMax - 1)
        #expect(!thread.canQueue)
        thread.outbox.typed = "one too many"
        #expect(!thread.enqueue())

        thread.cancel(on: surface)
        try await waitForQueue { !thread.busy }
        #expect(thread.queued.count == ChatThread.queueMax)
        #expect(thread.turns.map(\.words) == ["continue"])
        #expect(thread.outbox.typed == "one too many")
        #expect(posted == [Spoken.cancelled])
    }

    @Test func sendNowReturnsAPromptThatASecondSendNowOvertakes() async throws {
        let bus = AnnouncementBus(deliver: { _ in })
        let surface = UUID()
        let thread = ChatThread(machine: "mac", harness: .claudeCode)
        var sentPrompts: [String] = []
        var gates: [QueueGatedAsking] = []
        defer {
            thread.cancel()
            for gate in gates {
                gate.stop()
            }
        }
        let asking: (String) throws -> Asking = { words in
            sentPrompts.append(words)
            let gate = QueueGatedAsking()
            gates.append(gate)
            return gate
        }

        thread.outbox.typed = "first"
        thread.send(announcements: bus, surface: surface, asking: asking)
        try await waitForQueue { gates.first?.isWaiting == true }
        gates[0].finishArrival()
        try await waitForQueue { gates[0].isStreaming }
        for words in ["second", "third", "fourth"] {
            thread.outbox.typed = words
            #expect(thread.enqueue())
        }
        let prompts = thread.queued

        thread.sendNow(prompts[1].id, announcements: bus, surface: surface, asking: asking)
        thread.sendNow(prompts[2].id, announcements: bus, surface: surface, asking: asking)
        try await waitForQueue { gates.count == 2 && gates[1].isWaiting }
        #expect(sentPrompts == ["first", "fourth"])
        #expect(thread.queued.map(\.words) == ["second", "third"])

        thread.sendNow(prompts[1].id, announcements: bus, surface: surface, asking: asking)
        try await waitForQueue { gates.count == 3 && gates[2].isWaiting }
        #expect(sentPrompts == ["first", "fourth", "third"])
        #expect(thread.queued.map(\.words) == ["fourth", "second"])

        thread.cancel(on: surface)
        try await waitForQueue { !thread.busy }
        #expect(thread.queued.map(\.words) == ["third", "fourth", "second"])
        #expect(thread.turns.map(\.words) == ["first"])
    }
}
