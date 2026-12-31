import Foundation
import LunePhone
import Testing

@testable import Lune

private struct QueueStreamError: Error {}

@MainActor
struct ChatFollowUpQueueTests {
    private func reach(_ name: String, reached: Reached = .reached) -> MachineReach {
        MachineReach(name: name, via: name, reached: reached)
    }

    @Test func queueEnabledComposerAccessDistinguishesQueueOnlyDraftOnlyAndFull() {
        let online = reach("mac")
        let offline = reach("mac", reached: .unreached(why: Explained("offline"), since: nil))
        let reaching = reach("mac", reached: .reaching)

        let busyOnline = ComposerAccess(busy: true, reach: online, queue: .open)
        #expect(busyOnline == .queueOnly)
        #expect(busyOnline.canQueue)
        #expect(busyOnline.canSubmit)
        #expect(busyOnline.canDictate)
        #expect(!busyOnline.canSend)

        for away in [offline, reaching, nil] {
            let busyAway = ComposerAccess(busy: true, reach: away, queue: .open)
            #expect(busyAway == .draftOnly)
            #expect(!busyAway.canQueue)
            #expect(!busyAway.canSubmit)
            #expect(busyAway.canDictate)
        }

        let busyFull = ComposerAccess(busy: true, reach: online, queue: .full)
        #expect(busyFull == .draftOnly)
        #expect(!busyFull.canSubmit)
        #expect(busyFull.canDictate)

        let idleOnline = ComposerAccess(busy: false, reach: online, queue: .open)
        #expect(idleOnline == .full)
        #expect(idleOnline.canSend)
        #expect(idleOnline.canSubmit)
        #expect(!idleOnline.canQueue)
    }

    @Test func enqueueTrimsEnforcesCapAndProtectsDiscardGuards() {
        let thread = ChatThread(machine: "mac", harness: .claudeCode)
        #expect(thread.canDiscard)
        #expect(thread.empty)

        thread.outbox.typed = "   \n  "
        #expect(!thread.enqueue())
        #expect(thread.queued.isEmpty)

        for index in 1...ChatThread.queueMax {
            thread.outbox.typed = "  prompt \(index)  "
            #expect(thread.enqueue())
            #expect(thread.outbox.typed.isEmpty)
        }
        #expect(thread.queued.count == ChatThread.queueMax)
        #expect(!thread.canQueue)
        #expect(!thread.canDiscard)
        #expect(!thread.empty)
        #expect(thread.queued.first?.words == "prompt 1")
        #expect(thread.queued.last?.words == "prompt \(ChatThread.queueMax)")

        thread.outbox.typed = "overflow draft"
        #expect(!thread.enqueue())
        #expect(thread.outbox.typed == "overflow draft")
        #expect(thread.queued.count == ChatThread.queueMax)
    }

    @Test func editAndRemoveQueuedRespectExistingDraft() throws {
        let thread = ChatThread(machine: "mac", harness: .claudeCode)
        thread.outbox.typed = "first"
        #expect(thread.enqueue())
        thread.outbox.typed = "second"
        #expect(thread.enqueue())

        let first = try #require(thread.queued.first)
        let second = try #require(thread.queued.last)

        thread.outbox.typed = "unsent draft"
        #expect(!thread.editQueued(first.id))
        #expect(thread.outbox.typed == "unsent draft")
        #expect(thread.queued.map(\.words) == ["first", "second"])

        #expect(thread.editQueued(first.id, replacingDraft: true))
        #expect(thread.outbox.typed == "first")
        #expect(thread.queued.map(\.words) == ["second"])

        let removed = thread.removeQueued(second.id)
        #expect(removed?.words == "second")
        #expect(thread.queued.isEmpty)
    }

    @Test func chatThreadDrainsQueuedFollowUpsInFifoOrder() async throws {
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

        thread.outbox.typed = "first"
        thread.send(announcements: bus, surface: surface) { words in
            sentPrompts.append(words)
            let gate = QueueGatedAsking()
            gates.append(gate)
            return gate
        }
        try await waitForQueue { gates.first?.isWaiting == true }
        #expect(!thread.enqueue())

        gates[0].finishArrival()
        try await waitForQueue { gates.first?.isStreaming == true }
        #expect(!thread.outbox.locked)

        thread.outbox.typed = "second"
        #expect(thread.enqueue())
        thread.outbox.typed = "third"
        #expect(thread.enqueue())
        #expect(thread.queued.map(\.words) == ["second", "third"])

        gates[0].finishStream()
        try await waitForQueue { gates.count == 2 && gates[1].isWaiting }
        #expect(sentPrompts == ["first", "second"])
        #expect(thread.queued.map(\.words) == ["third"])

        gates[1].finishArrival()
        try await waitForQueue { gates[1].isStreaming }
        gates[1].finishStream()

        try await waitForQueue { gates.count == 3 && gates[2].isWaiting }
        #expect(sentPrompts == ["first", "second", "third"])
        #expect(thread.queued.isEmpty)

        gates[2].finishArrival()
        try await waitForQueue { gates[2].isStreaming }
        gates[2].finishStream()

        try await waitForQueue { !thread.busy }
        #expect(thread.turns.map(\.words) == ["first", "second", "third"])
        #expect(thread.queued.isEmpty)
    }

    @Test func chatThreadPausesQueueOnStreamErrorAndCancel() async throws {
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

        thread.outbox.typed = "first"
        thread.send(announcements: bus, surface: surface) { words in
            sentPrompts.append(words)
            let gate = QueueGatedAsking()
            gates.append(gate)
            return gate
        }
        try await waitForQueue { gates.first?.isWaiting == true }
        gates[0].finishArrival()
        try await waitForQueue { gates.first?.isStreaming == true }

        thread.outbox.typed = "keep me"
        #expect(thread.enqueue())

        gates[0].failStream(QueueStreamError())
        try await waitForQueue { !thread.busy }
        #expect(sentPrompts == ["first"])
        #expect(thread.queued.map(\.words) == ["keep me"])

        thread.outbox.typed = "second"
        thread.send(announcements: bus, surface: surface) { words in
            sentPrompts.append(words)
            let gate = QueueGatedAsking()
            gates.append(gate)
            return gate
        }
        try await waitForQueue { gates.count == 2 && gates[1].isWaiting }
        gates[1].finishArrival()
        try await waitForQueue { gates[1].isStreaming }

        thread.cancel(on: surface)
        try await waitForQueue { !thread.busy }
        #expect(sentPrompts == ["first", "second"])
        #expect(thread.queued.map(\.words) == ["keep me"])
    }

    @Test func sendNowCancelsActiveTurnAndSendsSelectedQueuedPromptPreservingDraft() async throws {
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
        try await waitForQueue { gates.first?.isStreaming == true }

        thread.outbox.typed = "second"
        #expect(thread.enqueue())
        thread.outbox.typed = "third"
        #expect(thread.enqueue())
        thread.outbox.typed = "in progress draft"

        let third = try #require(thread.queued.last)
        thread.sendNow(third.id, announcements: bus, surface: surface, asking: asking)

        try await waitForQueue { gates.count == 2 && gates[1].isWaiting }
        #expect(sentPrompts == ["first", "third"])
        #expect(thread.queued.map(\.words) == ["second"])
        #expect(thread.outbox.typed == "in progress draft")

        gates[1].finishArrival()
        try await waitForQueue { gates[1].isStreaming }
        gates[1].finishStream()

        try await waitForQueue { gates.count == 3 && gates[2].isWaiting }
        #expect(sentPrompts == ["first", "third", "second"])
        #expect(thread.queued.isEmpty)

        gates[2].finishArrival()
        try await waitForQueue { gates[2].isStreaming }
        gates[2].finishStream()

        try await waitForQueue { !thread.busy }
        #expect(thread.outbox.typed == "in progress draft")
    }
}
