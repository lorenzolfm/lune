import Accessibility
import Foundation
import LunePhone
import Observation
import SwiftUI
import Testing
import UIKit

@testable import Lune

private struct OutboxSendFailureError: Error {}

@MainActor
@Observable
private final class OutboxFeedbackStage {
    let surface = UUID()
    var outbox = Outbox()
    var isActive = true
    var showsComposer = true
    var appeared = false
    var composerMounted = false
}

private struct OutboxFeedbackProbe: View {
    let stage: OutboxFeedbackStage
    @State private var dictation = VoiceDictation()
    @FocusState private var typing: Bool

    var body: some View {
        Color.clear
            .outboxFeedback(stage.outbox, isActive: stage.isActive, surface: stage.surface)
            .onAppear { stage.appeared = true }
            .safeAreaInset(edge: .bottom) {
                if stage.isActive, stage.showsComposer {
                    AskComposer(
                        outbox: stage.outbox,
                        dictation: dictation,
                        prompt: "Reply",
                        access: .full,
                        typing: $typing,
                        send: {},
                        toggleDictation: {}
                    )
                    .onAppear { stage.composerMounted = true }
                    .onDisappear { stage.composerMounted = false }
                }
            }
    }
}

@MainActor
private final class OutboxSendGate {
    private enum State {
        case idle
        case waiting(CheckedContinuation<Void, Error>)
        case resolved
    }

    private var state: State = .idle

    var isWaiting: Bool {
        if case .waiting = state { true } else { false }
    }

    func wait() async throws {
        guard case .idle = state else {
            preconditionFailure("outbox send gate can only wait once")
        }
        try await withCheckedThrowingContinuation { continuation in
            state = .waiting(continuation)
        }
    }

    func finish() {
        guard case .waiting(let continuation) = state else {
            preconditionFailure("outbox send gate must be waiting before finish")
        }
        state = .resolved
        continuation.resume()
    }

    func fail(_ error: Error) {
        guard case .waiting(let continuation) = state else {
            preconditionFailure("outbox send gate must be waiting before fail")
        }
        state = .resolved
        continuation.resume(throwing: error)
    }

    func cancel() {
        guard case .waiting(let continuation) = state else { return }
        state = .resolved
        continuation.resume(throwing: CancellationError())
    }
}

@MainActor
struct OutboxFeedbackTests {
    private static let waitsMax = 200

    private func waitUntil(_ condition: () -> Bool) async throws {
        for _ in 0..<Self.waitsMax where !condition() {
            try await Task.sleep(for: .milliseconds(10))
        }
        try #require(condition())
    }

    private func withProbe(
        stage: OutboxFeedbackStage,
        bus: AnnouncementBus,
        _ body: () async throws -> Void
    ) async throws {
        let scene = try #require(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(
            rootView: OutboxFeedbackProbe(stage: stage).environment(bus))
        window.isHidden = false
        defer {
            window.rootViewController = nil
            window.isHidden = true
        }
        try await waitUntil { stage.appeared }
        try await body()
    }

    private func runGatedSend(
        on outbox: Outbox,
        words: String? = nil,
        succeeds: Bool = true,
        beforeComplete: () async throws -> Void = {}
    ) async throws -> OutboxSendOutcome {
        if let words {
            outbox.typed = words
        }
        let gate = OutboxSendGate()
        defer { gate.cancel() }
        let task = Task {
            await outbox.send { _ in try await gate.wait() }
        }
        defer { task.cancel() }
        try await waitUntil { gate.isWaiting }
        try await beforeComplete()
        if succeeds {
            gate.finish()
        } else {
            gate.fail(OutboxSendFailureError())
        }
        return await task.value
    }

    @Test func outboxFeedbackMapsSpokenAndSensoryOnlyWhenActive() {
        let typing = Outgoing.typing
        let sending = Outgoing.sending(words: "hi")
        let sent = Outgoing.sent(words: "hi")
        let failed = Outgoing.failed(words: "hi", why: "offline")

        #expect(OutboxFeedback(outgoing: typing, isActive: true) == .none)
        #expect(OutboxFeedback(outgoing: sending, isActive: true).spoken == Spoken("Sending", .low))
        #expect(OutboxFeedback(outgoing: sending, isActive: true).sensory == nil)
        #expect(OutboxFeedback(outgoing: sent, isActive: true).spoken == Spoken("Sent"))
        #expect(OutboxFeedback(outgoing: sent, isActive: true).sensory == .impact(weight: .light))
        #expect(
            OutboxFeedback(outgoing: failed, isActive: true).spoken
                == Spoken("Not sent: offline", .high))
        #expect(OutboxFeedback(outgoing: failed, isActive: true).sensory == .error)

        for outgoing in [typing, sending, sent, failed] {
            #expect(OutboxFeedback(outgoing: outgoing, isActive: false) == .none)
        }
    }

    @Test func outboxFeedbackFiresOnceWithComposerMounted() async throws {
        var delivered: [Spoken] = []
        let bus = AnnouncementBus(deliver: { delivered.append($0) })
        let stage = OutboxFeedbackStage()

        try await withProbe(stage: stage, bus: bus) {
            try await waitUntil { stage.composerMounted }

            let outcome = try await runGatedSend(on: stage.outbox, words: "hello") {
                try await waitUntil { delivered == [Spoken("Sending", .low)] }
            }
            #expect(outcome == .sent)
            try await waitUntil { delivered == [Spoken("Sending", .low), Spoken("Sent")] }
            try await Task.sleep(for: .milliseconds(50))
            #expect(delivered == [Spoken("Sending", .low), Spoken("Sent")])
        }
    }

    @Test func outboxFeedbackPersistsWhenComposerUnmountsMidSendAndOnRetry() async throws {
        var delivered: [Spoken] = []
        let bus = AnnouncementBus(deliver: { delivered.append($0) })
        let stage = OutboxFeedbackStage()

        try await withProbe(stage: stage, bus: bus) {
            try await waitUntil { stage.composerMounted }

            let failed = try await runGatedSend(
                on: stage.outbox, words: "retry", succeeds: false
            ) {
                try await waitUntil { delivered == [Spoken("Sending", .low)] }
                stage.showsComposer = false
                try await waitUntil { !stage.composerMounted }
            }
            #expect(failed == .failed)
            let expectedFailure = try #require(
                Outgoing.failed(words: "retry", why: reason(OutboxSendFailureError())).spoken)
            try await waitUntil { delivered == [Spoken("Sending", .low), expectedFailure] }

            let retried = try await runGatedSend(on: stage.outbox) {
                try await waitUntil { delivered.count == 3 }
                #expect(delivered.last == Spoken("Sending", .low))
            }
            #expect(retried == .sent)
            try await waitUntil { delivered.count == 4 }
            #expect(delivered.last == Spoken("Sent"))
        }
    }

    @Test func outboxFeedbackSuppressesWhenInactiveAndResumesWhenReactivated() async throws {
        var delivered: [Spoken] = []
        let bus = AnnouncementBus(deliver: { delivered.append($0) })
        let stage = OutboxFeedbackStage()
        stage.isActive = false

        try await withProbe(stage: stage, bus: bus) {
            let failed = try await runGatedSend(
                on: stage.outbox, words: "background", succeeds: false
            ) {
                try await Task.sleep(for: .milliseconds(30))
            }
            #expect(failed == .failed)

            let sent = try await runGatedSend(on: stage.outbox) {
                try await Task.sleep(for: .milliseconds(30))
            }
            #expect(sent == .sent)
            try await Task.sleep(for: .milliseconds(50))
            #expect(delivered.isEmpty)

            stage.isActive = true
            try await waitUntil { bus.isFrontmost(stage.surface) }
            try await Task.sleep(for: .milliseconds(50))
            #expect(delivered.isEmpty)

            let resumed = try await runGatedSend(on: stage.outbox, words: "active again") {
                try await waitUntil { delivered == [Spoken("Sending", .low)] }
            }
            #expect(resumed == .sent)
            try await waitUntil { delivered == [Spoken("Sending", .low), Spoken("Sent")] }
        }
    }

    @Test func outboxFeedbackSuppressesWhenCoveredByAnotherSurface() async throws {
        var delivered: [Spoken] = []
        let bus = AnnouncementBus(deliver: { delivered.append($0) })
        let stage = OutboxFeedbackStage()
        let sheet = UUID()

        try await withProbe(stage: stage, bus: bus) {
            try await waitUntil { bus.isFrontmost(stage.surface) }
            bus.uncover(sheet)
            #expect(!bus.isFrontmost(stage.surface))

            let covered = try await runGatedSend(on: stage.outbox, words: "covered") {
                try await Task.sleep(for: .milliseconds(30))
            }
            #expect(covered == .sent)
            try await Task.sleep(for: .milliseconds(50))
            #expect(delivered.isEmpty)

            bus.close(sheet)
            #expect(bus.isFrontmost(stage.surface))

            let uncovered = try await runGatedSend(on: stage.outbox, words: "front") {
                try await waitUntil { delivered == [Spoken("Sending", .low)] }
            }
            #expect(uncovered == .sent)
            try await waitUntil { delivered == [Spoken("Sending", .low), Spoken("Sent")] }
        }
    }
}

extension OutboxFeedbackTests {
    @Test func dismissFailureClearsFailedWhilePreservingDraftAndOtherStates() async throws {
        let outbox = Outbox()
        outbox.dismissFailure()
        #expect(outbox.outgoing == .typing)

        let failed = try await runGatedSend(on: outbox, words: "keep me", succeeds: false)
        #expect(failed == .failed)

        outbox.dismissFailure()
        #expect(outbox.outgoing == .typing)
        #expect(outbox.typed == "keep me")
        #expect(outbox.ready)

        let sent = try await runGatedSend(on: outbox, words: "hello") {
            outbox.dismissFailure()
            #expect(outbox.locked)
            #expect(outbox.outgoing == .sending(words: "hello"))
        }
        #expect(sent == .sent)
        outbox.dismissFailure()
        #expect(outbox.outgoing == .sent(words: "hello"))
    }

    @Test func clearingDraftClearsFailureWhileNonEmptyEditKeepsIt() async throws {
        let outbox = Outbox()
        let first = try await runGatedSend(on: outbox, words: "helo", succeeds: false)
        #expect(first == .failed)

        outbox.typed = "hello"
        guard case .failed(let words, _) = outbox.outgoing else {
            Issue.record("expected non-empty edit to preserve failure, not \(outbox.outgoing)")
            return
        }
        #expect(words == "helo")

        outbox.typed = ""
        #expect(outbox.outgoing == .typing)

        let second = try await runGatedSend(on: outbox, words: "again", succeeds: false)
        #expect(second == .failed)

        outbox.typed = "  \n\t "
        #expect(outbox.outgoing == .typing)
    }

    @Test func loadingOrReplacingDraftClearsFailureWithoutClearingOnRejectedLoad() async throws {
        let outbox = Outbox()
        let first = try await runGatedSend(on: outbox, words: "original", succeeds: false)
        #expect(first == .failed)

        #expect(!outbox.loadDraft("other"))
        #expect(outbox.typed == "original")
        guard case .failed = outbox.outgoing else {
            Issue.record("expected rejected loadDraft to preserve failure, not \(outbox.outgoing)")
            return
        }

        #expect(outbox.loadDraft("original"))
        #expect(outbox.typed == "original")
        #expect(outbox.outgoing == .typing)

        let second = try await runGatedSend(on: outbox, words: "stale", succeeds: false)
        #expect(second == .failed)

        outbox.replaceDraft("replacement")
        #expect(outbox.typed == "replacement")
        #expect(outbox.outgoing == .typing)
    }

    @Test func failedToTypingTransitionsEmitNoAnnouncementOrSensoryFeedback() async throws {
        var delivered: [Spoken] = []
        let bus = AnnouncementBus(deliver: { delivered.append($0) })
        let stage = OutboxFeedbackStage()
        let expectedFailure = try #require(
            Outgoing.failed(words: "hello", why: reason(OutboxSendFailureError())).spoken)

        try await withProbe(stage: stage, bus: bus) {
            try await waitUntil { stage.composerMounted }

            let first = try await runGatedSend(on: stage.outbox, words: "hello", succeeds: false)
            #expect(first == .failed)
            try await waitUntil { delivered == [Spoken("Sending", .low), expectedFailure] }

            stage.outbox.dismissFailure()
            #expect(OutboxFeedback(outgoing: stage.outbox.outgoing, isActive: true) == .none)
            try await Task.sleep(for: .milliseconds(50))
            #expect(delivered == [Spoken("Sending", .low), expectedFailure])

            let second = try await runGatedSend(on: stage.outbox, words: "hello", succeeds: false)
            #expect(second == .failed)
            try await waitUntil { delivered.count == 4 }

            stage.outbox.typed = ""
            #expect(OutboxFeedback(outgoing: stage.outbox.outgoing, isActive: true) == .none)
            try await Task.sleep(for: .milliseconds(50))
            #expect(delivered.count == 4)

            let third = try await runGatedSend(on: stage.outbox, words: "hello", succeeds: false)
            #expect(third == .failed)
            try await waitUntil { delivered.count == 6 }

            stage.outbox.replaceDraft("fresh")
            #expect(OutboxFeedback(outgoing: stage.outbox.outgoing, isActive: true) == .none)
            try await Task.sleep(for: .milliseconds(50))
            #expect(delivered.count == 6)
        }
    }
}
