import Accessibility
import Foundation
import LunePhone
import Testing

@testable import Lune

nonisolated private final class GatedAsking: Asking, @unchecked Sendable {
    private enum State {
        case idle
        case waiting(CheckedContinuation<Void, Error>)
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

    override func arrived() async throws {
        try await withCheckedThrowingContinuation { continuation in
            let alreadyStopped = state.withLock { current -> Bool in
                switch current {
                case .idle:
                    current = .waiting(continuation)
                    return false
                case .stopped:
                    return true
                case .waiting:
                    preconditionFailure("gated asking can only await arrival once")
                }
            }
            if alreadyStopped {
                continuation.resume(throwing: CancellationError())
            }
        }
    }

    override func next() async throws -> Step? {
        nil
    }

    override func stop() {
        let waiter = state.withLock { current -> CheckedContinuation<Void, Error>? in
            switch current {
            case .waiting(let continuation):
                current = .stopped
                return continuation
            case .idle:
                current = .stopped
                return nil
            case .stopped:
                return nil
            }
        }
        waiter?.resume(throwing: CancellationError())
    }
}

@MainActor
struct WaitingAndCancelAnnouncementTests {
    private func waitUntil(_ condition: () -> Bool) async throws {
        for _ in 0..<200 where !condition() {
            try await Task.sleep(for: .milliseconds(5))
        }
        try #require(condition())
    }

    @Test func waitingNoticeSettlesAfterSentWithoutInterruptingConfirmation() async {
        var posted: [Spoken] = []
        let sleeps = TestSleeps()
        let bus = AnnouncementBus(
            deliver: { posted.append($0) }, sleep: { try await sleeps.wait(for: $0) })
        let surface = UUID()
        let tracker = SettledAnnouncementTracker()
        let waiting = SettledSpoken(
            Spoken("Waiting for Claude", .low), settles: AnnouncementBus.busySettle)

        bus.uncover(surface)
        bus.post(Spoken("Sent"), on: surface)
        tracker.sync(waiting, isActive: true, surface: surface, in: bus)
        await Task.yield()
        #expect(posted == [Spoken("Sent")])

        sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [Spoken("Sent"), Spoken("Waiting for Claude", .low)])
    }

    @Test func fastTurnClearsWaitingBeforeBusySettleWithoutSpeaking() async {
        var posted: [Spoken] = []
        let sleeps = TestSleeps()
        let bus = AnnouncementBus(
            deliver: { posted.append($0) }, sleep: { try await sleeps.wait(for: $0) })
        let surface = UUID()
        let tracker = SettledAnnouncementTracker()
        let waiting = SettledSpoken(
            Spoken("Waiting for Codex", .low), settles: AnnouncementBus.busySettle)

        bus.uncover(surface)
        bus.post(Spoken("Sent"), on: surface)
        tracker.sync(waiting, isActive: true, surface: surface, in: bus)
        await Task.yield()
        #expect(posted == [Spoken("Sent")])

        tracker.cancelIfChanged(nil, in: bus)
        tracker.sync(nil, isActive: true, surface: surface, in: bus)
        sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [Spoken("Sent")])
    }

    @Test func chatThreadCancelSpeaksCancelledWhenSurfaceIsFrontmost() async throws {
        var posted: [Spoken] = []
        let bus = AnnouncementBus(deliver: { posted.append($0) })
        let surface = UUID()
        let thread = ChatThread(machine: "mac", harness: .claudeCode)
        let gated = GatedAsking()

        bus.uncover(surface)
        thread.outbox.typed = "hello"
        let delivery = Task {
            await thread.deliver(announcements: bus, surface: surface) { _ in gated }
        }
        try await waitUntil { gated.isWaiting }

        delivery.cancel()
        await delivery.value
        #expect(posted == [Spoken.cancelled])
        #expect(!thread.busy)
    }

    @Test func chatThreadCancelWhileCoveredSuppressesCancelledAndPreservesFrontPending()
        async throws
    {
        var posted: [Spoken] = []
        let sleeps = TestSleeps()
        let bus = AnnouncementBus(
            deliver: { posted.append($0) }, sleep: { try await sleeps.wait(for: $0) })
        let chatSurface = UUID()
        let sheetSurface = UUID()
        let sheetNotice = Spoken("Loading brief…", .low)
        let thread = ChatThread(machine: "mac", harness: .claudeCode)
        let gated = GatedAsking()

        bus.uncover(chatSurface)
        thread.outbox.typed = "hello"
        let delivery = Task {
            await thread.deliver(announcements: bus, surface: chatSurface) { _ in gated }
        }
        try await waitUntil { gated.isWaiting }

        bus.uncover(sheetSurface)
        bus.post(sheetNotice, settles: AnnouncementBus.busySettle, on: sheetSurface)
        await Task.yield()

        delivery.cancel()
        await delivery.value
        #expect(posted.isEmpty)

        sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [sheetNotice])
    }

    @Test func closedAskSurfaceSuppressesCancelledAndPreservesUnderlyingPending() async {
        var posted: [Spoken] = []
        let sleeps = TestSleeps()
        let bus = AnnouncementBus(
            deliver: { posted.append($0) }, sleep: { try await sleeps.wait(for: $0) })
        let underlying = UUID()
        let askSurface = UUID()
        let underlyingNotice = Spoken("Loading agent screen", .low)

        bus.uncover(underlying)
        bus.uncover(askSurface)
        bus.close(askSurface)

        bus.post(underlyingNotice, settles: AnnouncementBus.busySettle, on: underlying)
        await Task.yield()

        bus.post(.cancelled, on: askSurface)
        #expect(posted.isEmpty)

        sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [underlyingNotice])
    }
}
