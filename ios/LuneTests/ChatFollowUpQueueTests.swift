import Foundation
import LunePhone
import Testing

@testable import Lune

private struct QueueStreamError: Error {}

nonisolated private final class QueueGatedAsking: Asking, @unchecked Sendable {
    private enum State {
        case idle
        case waiting(CheckedContinuation<Void, Error>)
        case arrived
        case streaming(CheckedContinuation<Step?, Error>)
        case stopped
    }

    private let state = LockedBox<State>(.idle)

    init() {
        super.init(noHandle: .init())
    }

    required init(unsafeFromHandle handle: UInt64) {
        super.init(unsafeFromHandle: handle)
    }

    var isWaiting: Bool {
        state.withLock {
            if case .waiting = $0 { true } else { false }
        }
    }

    var isStreaming: Bool {
        state.withLock {
            if case .streaming = $0 { true } else { false }
        }
    }

    func finishArrival() {
        let waiter = state.withLock { current -> CheckedContinuation<Void, Error>? in
            guard case .waiting(let continuation) = current else { return nil }
            current = .arrived
            return continuation
        }
        waiter?.resume()
    }

    func finishStream() {
        let waiter = state.withLock { current -> CheckedContinuation<Step?, Error>? in
            switch current {
            case .streaming(let continuation):
                current = .stopped
                return continuation
            case .arrived, .idle, .stopped:
                current = .stopped
                return nil
            case .waiting:
                preconditionFailure("cannot finish stream while awaiting arrival")
            }
        }
        waiter?.resume(returning: nil)
    }

    func failStream(_ error: Error) {
        let waiter = state.withLock { current -> CheckedContinuation<Step?, Error>? in
            switch current {
            case .streaming(let continuation):
                current = .stopped
                return continuation
            case .arrived, .idle, .stopped:
                current = .stopped
                return nil
            case .waiting:
                preconditionFailure("cannot fail stream while awaiting arrival")
            }
        }
        waiter?.resume(throwing: error)
    }

    override func arrived() async throws {
        try await withCheckedThrowingContinuation { continuation in
            let alreadyStopped = state.withLock { current -> Bool in
                switch current {
                case .idle:
                    current = .waiting(continuation)
                    return false
                case .stopped:
                    return true
                case .waiting, .arrived, .streaming:
                    preconditionFailure("gated asking can only await arrival once")
                }
            }
            if alreadyStopped {
                continuation.resume(throwing: CancellationError())
            }
        }
    }

    override func next() async throws -> Step? {
        try await withCheckedThrowingContinuation { continuation in
            let finishImmediately = state.withLock { current -> Bool in
                switch current {
                case .arrived:
                    current = .streaming(continuation)
                    return false
                case .stopped:
                    return true
                case .idle, .waiting, .streaming:
                    preconditionFailure("gated asking can only stream once after arrival")
                }
            }
            if finishImmediately {
                continuation.resume(returning: nil)
            }
        }
    }

    override func stop() {
        enum ResumeTarget {
            case none
            case arrival(CheckedContinuation<Void, Error>)
            case stream(CheckedContinuation<Step?, Error>)
        }
        let target = state.withLock { current -> ResumeTarget in
            switch current {
            case .waiting(let continuation):
                current = .stopped
                return .arrival(continuation)
            case .streaming(let continuation):
                current = .stopped
                return .stream(continuation)
            case .idle, .arrived, .stopped:
                current = .stopped
                return .none
            }
        }
        switch target {
        case .none:
            break
        case .arrival(let continuation):
            continuation.resume(throwing: CancellationError())
        case .stream(let continuation):
            continuation.resume(throwing: CancellationError())
        }
    }
}

@MainActor
struct ChatFollowUpQueueTests {
    private static let waitsMax = 200

    private func waitUntil(_ condition: () -> Bool) async throws {
        for _ in 0..<Self.waitsMax where !condition() {
            try await Task.sleep(for: .milliseconds(5))
        }
        try #require(condition())
    }

    private func reach(_ name: String, reached: Reached = .reached) -> MachineReach {
        MachineReach(name: name, via: name, reached: reached)
    }

    @Test func queueEnabledComposerAccessDistinguishesQueueOnlyDraftOnlyAndFull() {
        let online = reach("mac")
        let offline = reach("mac", reached: .unreached(why: Explained("offline"), since: nil))
        let reaching = reach("mac", reached: .reaching)

        let busyOnline = ComposerAccess(busy: true, reach: online, allowsQueue: true)
        #expect(busyOnline == .queueOnly)
        #expect(busyOnline.canQueue)
        #expect(busyOnline.canSubmit)
        #expect(busyOnline.canDictate)
        #expect(!busyOnline.canSend)

        for away in [offline, reaching, nil] {
            let busyAway = ComposerAccess(busy: true, reach: away, allowsQueue: true)
            #expect(busyAway == .draftOnly)
            #expect(!busyAway.canQueue)
            #expect(!busyAway.canSubmit)
            #expect(busyAway.canDictate)
        }

        let idleOnline = ComposerAccess(busy: false, reach: online, allowsQueue: true)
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
        try await waitUntil { gates.first?.isWaiting == true }
        #expect(!thread.enqueue())

        gates[0].finishArrival()
        try await waitUntil { gates.first?.isStreaming == true }
        #expect(!thread.outbox.locked)

        thread.outbox.typed = "second"
        #expect(thread.enqueue())
        thread.outbox.typed = "third"
        #expect(thread.enqueue())
        #expect(thread.queued.map(\.words) == ["second", "third"])

        gates[0].finishStream()
        try await waitUntil { gates.count == 2 && gates[1].isWaiting }
        #expect(sentPrompts == ["first", "second"])
        #expect(thread.queued.map(\.words) == ["third"])

        gates[1].finishArrival()
        try await waitUntil { gates[1].isStreaming }
        gates[1].finishStream()

        try await waitUntil { gates.count == 3 && gates[2].isWaiting }
        #expect(sentPrompts == ["first", "second", "third"])
        #expect(thread.queued.isEmpty)

        gates[2].finishArrival()
        try await waitUntil { gates[2].isStreaming }
        gates[2].finishStream()

        try await waitUntil { !thread.busy }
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
        try await waitUntil { gates.first?.isWaiting == true }
        gates[0].finishArrival()
        try await waitUntil { gates.first?.isStreaming == true }

        thread.outbox.typed = "keep me"
        #expect(thread.enqueue())

        gates[0].failStream(QueueStreamError())
        try await waitUntil { !thread.busy }
        #expect(sentPrompts == ["first"])
        #expect(thread.queued.map(\.words) == ["keep me"])

        thread.outbox.typed = "second"
        thread.send(announcements: bus, surface: surface) { words in
            sentPrompts.append(words)
            let gate = QueueGatedAsking()
            gates.append(gate)
            return gate
        }
        try await waitUntil { gates.count == 2 && gates[1].isWaiting }
        gates[1].finishArrival()
        try await waitUntil { gates[1].isStreaming }

        thread.cancel(on: surface)
        try await waitUntil { !thread.busy }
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
        try await waitUntil { gates.first?.isWaiting == true }
        gates[0].finishArrival()
        try await waitUntil { gates.first?.isStreaming == true }

        thread.outbox.typed = "second"
        #expect(thread.enqueue())
        thread.outbox.typed = "third"
        #expect(thread.enqueue())
        thread.outbox.typed = "in progress draft"

        let third = try #require(thread.queued.last)
        thread.sendNow(third.id, announcements: bus, surface: surface, asking: asking)

        try await waitUntil { gates.count == 2 && gates[1].isWaiting }
        #expect(sentPrompts == ["first", "third"])
        #expect(thread.queued.map(\.words) == ["second"])
        #expect(thread.outbox.typed == "in progress draft")

        gates[1].finishArrival()
        try await waitUntil { gates[1].isStreaming }
        gates[1].finishStream()

        try await waitUntil { gates.count == 3 && gates[2].isWaiting }
        #expect(sentPrompts == ["first", "third", "second"])
        #expect(thread.queued.isEmpty)

        gates[2].finishArrival()
        try await waitUntil { gates[2].isStreaming }
        gates[2].finishStream()

        try await waitUntil { !thread.busy }
        #expect(thread.outbox.typed == "in progress draft")
    }
}
