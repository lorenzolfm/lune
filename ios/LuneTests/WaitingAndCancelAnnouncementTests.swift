import Accessibility
import Foundation
import LunePhone
import Testing

@testable import Lune

nonisolated private final class GatedAsking: Asking, @unchecked Sendable {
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
            case .idle, .arrived:
                current = .stopped
                return .none
            case .stopped:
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
struct WaitingAndCancelAnnouncementTests {
    private static let waitsMax = 200

    private func waitUntil(_ condition: () -> Bool) async throws {
        for _ in 0..<Self.waitsMax where !condition() {
            try await Task.sleep(for: .milliseconds(5))
        }
        try #require(condition())
    }

    @Test func askViewWaitingAnnouncementSettlesAfterSentWithoutInterruptingConfirmation()
        async throws
    {
        var posted: [Spoken] = []
        let sleeps = TestSleeps()
        let bus = AnnouncementBus(
            deliver: { posted.append($0) }, sleep: { try await sleeps.wait(for: $0) })
        let surface = UUID()
        let tracker = SettledAnnouncementTracker()
        let waiting = try #require(AskView.waitingAnnouncement(isWaiting: true))

        #expect(AskView.waitingAnnouncement(isWaiting: false) == nil)
        #expect(waiting.settles == AnnouncementBus.busySettle)

        bus.uncover(surface)
        bus.post(Spoken("Sent"), on: surface)
        tracker.sync(waiting, isActive: true, surface: surface, in: bus)
        await Task.yield()
        #expect(posted == [Spoken("Sent")])

        await sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [Spoken("Sent"), Spoken("Waiting for Claude", .low)])
    }

    @Test func chatThreadWaitingAnnouncementTracksStreamingAndClearsBeforeBusySettle()
        async throws
    {
        var posted: [Spoken] = []
        let sleeps = TestSleeps()
        let bus = AnnouncementBus(
            deliver: { posted.append($0) }, sleep: { try await sleeps.wait(for: $0) })
        let surface = UUID()
        let tracker = SettledAnnouncementTracker()
        let thread = ChatThread(machine: "mac", harness: .codex)
        let gated = GatedAsking()
        defer {
            thread.cancel()
            gated.stop()
        }

        bus.uncover(surface)
        #expect(thread.waitingAnnouncement == nil)

        thread.outbox.typed = "hello"
        thread.send(announcements: bus, surface: surface) { _ in gated }
        try await waitUntil { gated.isWaiting }
        #expect(thread.outbox.locked)
        #expect(thread.waitingAnnouncement == nil)

        gated.finishArrival()
        try await waitUntil { gated.isStreaming }
        let waiting = try #require(thread.waitingAnnouncement)
        #expect(
            waiting
                == SettledSpoken(
                    Spoken("Waiting for Codex", .low), settles: AnnouncementBus.busySettle))

        bus.post(Spoken("Sent"), on: surface)
        tracker.sync(waiting, isActive: true, surface: surface, in: bus)
        await Task.yield()
        #expect(posted == [Spoken("Sent")])

        gated.finishStream()
        try await waitUntil { !thread.busy }
        #expect(thread.waitingAnnouncement == nil)

        tracker.cancelIfChanged(thread.waitingAnnouncement, in: bus)
        tracker.sync(thread.waitingAnnouncement, isActive: true, surface: surface, in: bus)
        await sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [Spoken("Sent")])
    }

    @Test func chatThreadCancelSpeaksCancelledWhenSurfaceIsFrontmost() async throws {
        var posted: [Spoken] = []
        let bus = AnnouncementBus(deliver: { posted.append($0) })
        let surface = UUID()
        let thread = ChatThread(machine: "mac", harness: .claudeCode)
        let gated = GatedAsking()
        defer {
            thread.cancel()
            gated.stop()
        }

        bus.uncover(surface)
        thread.outbox.typed = "hello"
        thread.send(announcements: bus, surface: surface) { _ in gated }
        try await waitUntil { gated.isWaiting }

        thread.cancel(on: surface)
        try await waitUntil { !thread.busy }
        #expect(posted == [Spoken.cancelled])
    }

    @Test func chatThreadCancelOnRemountedSurfaceSpeaksCancelledWhenFrontmost() async throws {
        var posted: [Spoken] = []
        let bus = AnnouncementBus(deliver: { posted.append($0) })
        let initialSurface = UUID()
        let remountedSurface = UUID()
        let thread = ChatThread(machine: "mac", harness: .claudeCode)
        let gated = GatedAsking()
        defer {
            thread.cancel()
            gated.stop()
        }

        bus.uncover(initialSurface)
        thread.outbox.typed = "hello"
        thread.send(announcements: bus, surface: initialSurface) { _ in gated }
        try await waitUntil { gated.isWaiting }

        bus.close(initialSurface)
        bus.uncover(remountedSurface)

        thread.cancel(on: remountedSurface)
        try await waitUntil { !thread.busy }
        #expect(posted == [Spoken.cancelled])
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
        defer {
            thread.cancel()
            gated.stop()
        }

        bus.uncover(chatSurface)
        thread.outbox.typed = "hello"
        thread.send(announcements: bus, surface: chatSurface) { _ in gated }
        try await waitUntil { gated.isWaiting }

        bus.uncover(sheetSurface)
        bus.post(sheetNotice, settles: AnnouncementBus.busySettle, on: sheetSurface)
        await Task.yield()

        thread.cancel()
        try await waitUntil { !thread.busy }
        #expect(posted.isEmpty)

        await sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [sheetNotice])
    }

    @Test func chatThreadIgnoresReentrantSendWhileBusyWithoutClobberingActiveDelivery() async throws
    {
        var posted: [Spoken] = []
        let bus = AnnouncementBus(deliver: { posted.append($0) })
        let surface = UUID()
        let thread = ChatThread(machine: "mac", harness: .claudeCode)
        let gated = GatedAsking()
        var secondAsked = false
        defer {
            thread.cancel()
            gated.stop()
        }

        bus.uncover(surface)
        thread.outbox.typed = "first"
        thread.send(announcements: bus, surface: surface) { _ in gated }
        try await waitUntil { gated.isWaiting }

        thread.send(announcements: bus, surface: surface) { _ in
            secondAsked = true
            return GatedAsking()
        }
        await Task.yield()
        #expect(!secondAsked)
        #expect(thread.busy)

        thread.cancel(on: surface)
        try await waitUntil { !thread.busy }
        #expect(posted == [Spoken.cancelled])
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

        await sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [underlyingNotice])
    }
}
