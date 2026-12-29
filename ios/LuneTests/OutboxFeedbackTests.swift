import Accessibility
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
            .onAppear { stage.appeared = true }
            .outboxFeedback(stage.outbox, isActive: stage.isActive)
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
    private var continuation: CheckedContinuation<Void, Error>?

    var isWaiting: Bool { continuation != nil }

    func wait() async throws {
        try await withCheckedThrowingContinuation { continuation in
            self.continuation = continuation
        }
    }

    func finish() {
        let pending = continuation
        continuation = nil
        pending?.resume()
    }

    func fail(_ error: Error) {
        let pending = continuation
        continuation = nil
        pending?.resume(throwing: error)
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
        window.isHidden = false
        defer { window.isHidden = true }
        window.rootViewController = UIHostingController(
            rootView: OutboxFeedbackProbe(stage: stage).environment(bus))
        try await waitUntil { stage.appeared }
        try await body()
    }

    @Test func outgoingMapsSensoryFeedbackOnlyWhenActive() {
        #expect(Outgoing.typing.outboxSensoryFeedback() == nil)
        #expect(Outgoing.sending(words: "hi").outboxSensoryFeedback() == nil)
        #expect(Outgoing.sent(words: "hi").outboxSensoryFeedback() == .impact(weight: .light))
        #expect(Outgoing.failed(words: "hi", why: "offline").outboxSensoryFeedback() == .error)

        #expect(Outgoing.typing.outboxSensoryFeedback(isActive: false) == nil)
        #expect(Outgoing.sending(words: "hi").outboxSensoryFeedback(isActive: false) == nil)
        #expect(Outgoing.sent(words: "hi").outboxSensoryFeedback(isActive: false) == nil)
        #expect(
            Outgoing.failed(words: "hi", why: "offline").outboxSensoryFeedback(isActive: false)
                == nil)
    }

    @Test func outboxFeedbackFiresOnceWithComposerMounted() async throws {
        var delivered: [Spoken] = []
        let bus = AnnouncementBus(deliver: { delivered.append($0) })
        let stage = OutboxFeedbackStage()

        try await withProbe(stage: stage, bus: bus) {
            try await waitUntil { stage.composerMounted }

            stage.outbox.typed = "hello"
            let gate = OutboxSendGate()
            let sendTask = Task {
                await stage.outbox.send { _ in try await gate.wait() }
            }
            try await waitUntil { delivered == [Spoken("Sending", .low)] }
            gate.finish()
            #expect(await sendTask.value == .sent)
            try await waitUntil { delivered == [Spoken("Sending", .low), Spoken("Sent")] }
            try await Task.sleep(for: .milliseconds(50))
            #expect(delivered == [Spoken("Sending", .low), Spoken("Sent")])
        }
    }

    @Test func outboxFeedbackPersistsAfterComposerUnmounts() async throws {
        var delivered: [Spoken] = []
        let bus = AnnouncementBus(deliver: { delivered.append($0) })
        let stage = OutboxFeedbackStage()

        try await withProbe(stage: stage, bus: bus) {
            try await waitUntil { stage.composerMounted }
            stage.showsComposer = false
            try await waitUntil { !stage.composerMounted }

            stage.outbox.typed = "retry"
            let failGate = OutboxSendGate()
            let failTask = Task {
                await stage.outbox.send { _ in try await failGate.wait() }
            }
            try await waitUntil { delivered == [Spoken("Sending", .low)] }
            failGate.fail(OutboxSendFailureError())
            #expect(await failTask.value == .failed)
            let expectedFailure = try #require(
                Outgoing.failed(words: "retry", why: reason(OutboxSendFailureError())).spoken)
            try await waitUntil { delivered == [Spoken("Sending", .low), expectedFailure] }

            let retryGate = OutboxSendGate()
            let retryTask = Task {
                await stage.outbox.send { _ in try await retryGate.wait() }
            }
            try await waitUntil { delivered.count == 3 }
            #expect(delivered.last == Spoken("Sending", .low))
            retryGate.finish()
            #expect(await retryTask.value == .sent)
            try await waitUntil { delivered.count == 4 }
            #expect(delivered.last == Spoken("Sent"))
        }
    }

    @Test func outboxFeedbackSuppressesAnnouncementsWhenInactive() async throws {
        var delivered: [Spoken] = []
        let bus = AnnouncementBus(deliver: { delivered.append($0) })
        let stage = OutboxFeedbackStage()
        stage.isActive = false

        try await withProbe(stage: stage, bus: bus) {
            stage.outbox.typed = "background"
            let failGate = OutboxSendGate()
            let failTask = Task {
                await stage.outbox.send { _ in try await failGate.wait() }
            }
            try await waitUntil { failGate.isWaiting }
            try await Task.sleep(for: .milliseconds(30))
            failGate.fail(OutboxSendFailureError())
            #expect(await failTask.value == .failed)

            let sentGate = OutboxSendGate()
            let sentTask = Task {
                await stage.outbox.send { _ in try await sentGate.wait() }
            }
            try await waitUntil { sentGate.isWaiting }
            try await Task.sleep(for: .milliseconds(30))
            sentGate.finish()
            #expect(await sentTask.value == .sent)
            try await Task.sleep(for: .milliseconds(50))
            #expect(delivered.isEmpty)

            stage.isActive = true
            try await Task.sleep(for: .milliseconds(50))
            #expect(delivered.isEmpty)
        }
    }
}
