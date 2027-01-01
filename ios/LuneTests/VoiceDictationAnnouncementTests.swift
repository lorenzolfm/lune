import Accessibility
import Dispatch
import Foundation
import Testing

@testable import Lune

@MainActor
struct VoiceDictationAnnouncementTests {
    private func makeDictation(
        queue: DispatchQueue,
        startSession: @escaping AudioCapture.StartSession
    ) -> VoiceDictation {
        VoiceDictation(
            capture: AudioCapture(queue: queue, startSession: startSession),
            requestSpeech: { nil },
            requestMicrophone: { true }
        )
    }

    private func waitUntil(_ condition: @MainActor () -> Bool) async {
        for _ in 0..<200 {
            if condition() {
                return
            }
            try? await Task.sleep(for: .milliseconds(5))
        }
    }

    private func drain(_ queue: DispatchQueue) async {
        await withCheckedContinuation { done in
            queue.async {
                done.resume()
            }
        }
    }

    @Test func dictationAnnouncesListeningAndStopThroughAnnouncementBusAndCancelsPending() async {
        let queue = DispatchQueue(
            label: "com.lorenzolfm.lune.tests.voice.bus", qos: .userInitiated)
        var posted: [Spoken] = []
        let sleeps = TestSleeps()
        let bus = AnnouncementBus(
            deliver: { posted.append($0) }, sleep: { try await sleeps.wait(for: $0) })
        let surface = UUID()
        bus.uncover(surface)

        bus.post(
            Spoken("Waiting for Claude", .low), settles: AnnouncementBus.busySettle, on: surface)
        await Task.yield()

        let dictation = makeDictation(queue: queue) { _ in
            CaptureHandle(cancel: {})
        }
        let outbox = Outbox()

        dictation.toggle(into: outbox, announcements: bus, surface: surface)
        await waitUntil { dictation.isListening }
        await sleeps.resumeAll()
        await Task.yield()

        #expect(posted == [Spoken("Dictation listening")])
        #expect(bus.cue.spoken == Spoken("Dictation listening"))

        dictation.stop()
        await drain(queue)

        #expect(posted == [Spoken("Dictation listening"), Spoken("Dictation stopped")])
        #expect(bus.cue.spoken == Spoken("Dictation stopped"))
    }

    @Test func dictationFinishRetainsActiveSessionAnnouncementsAndSurface() async {
        let queue = DispatchQueue(
            label: "com.lorenzolfm.lune.tests.voice.bus-finish", qos: .userInitiated)
        var posted: [Spoken] = []
        let bus = AnnouncementBus(deliver: { posted.append($0) })
        let surface = UUID()
        bus.uncover(surface)

        let emitter = LockedBox<AudioCapture.EventHandler?>(nil)
        let dictation = makeDictation(queue: queue) { onEvent in
            emitter.withLock { $0 = onEvent }
            return CaptureHandle(cancel: {})
        }
        let outbox = Outbox()

        dictation.finish()
        #expect(posted.isEmpty)

        dictation.toggle(into: outbox, announcements: bus, surface: surface)
        await waitUntil { dictation.isListening }

        dictation.finish()
        #expect(dictation.state == .finishing)
        emitter.withLock { $0 }?(.transcript("done", isFinal: true))
        await waitUntil { !dictation.isActive }
        await drain(queue)

        #expect(outbox.typed == "done")
        #expect(posted == [Spoken("Dictation listening"), Spoken("Dictation stopped")])
        #expect(bus.cue.spoken == Spoken("Dictation stopped"))
    }

    @Test func dictationAnnouncesPermissionAndCaptureFailuresThroughAnnouncementBus() async {
        let queue = DispatchQueue(
            label: "com.lorenzolfm.lune.tests.voice.bus-failures", qos: .userInitiated)
        var posted: [Spoken] = []
        let bus = AnnouncementBus(deliver: { posted.append($0) })
        let surface = UUID()
        bus.uncover(surface)

        let refusal = DictationNotice(message: "Speech recognition is off.", opensSettings: true)
        let denied = VoiceDictation(
            requestSpeech: { refusal },
            requestMicrophone: { false }
        )
        denied.toggle(into: Outbox(), announcements: bus, surface: surface)
        await waitUntil { denied.notice != nil }
        #expect(posted == [Spoken(refusal.message)])
        #expect(bus.cue.spoken == Spoken(refusal.message))

        let startFailed = VoiceDictation(
            capture: AudioCapture(queue: queue) { _ in
                throw VoiceStartError.unavailable
            },
            requestSpeech: { nil },
            requestMicrophone: { true }
        )
        startFailed.toggle(into: Outbox(), announcements: bus, surface: surface)
        await waitUntil { startFailed.notice != nil }
        #expect(posted == [Spoken(refusal.message), Spoken(VoiceStartError.unavailable.message)])

        let emitter = LockedBox<AudioCapture.EventHandler?>(nil)
        let midFailure = VoiceDictation(
            capture: AudioCapture(queue: queue) { onEvent in
                emitter.withLock { $0 = onEvent }
                return CaptureHandle(cancel: {})
            },
            requestSpeech: { nil },
            requestMicrophone: { true }
        )
        midFailure.toggle(into: Outbox(), announcements: bus, surface: surface)
        await waitUntil { midFailure.isListening }
        emitter.withLock { $0 }?(.failed("audio lost"))
        await waitUntil { !midFailure.isActive }
        await drain(queue)

        #expect(
            posted == [
                Spoken(refusal.message),
                Spoken(VoiceStartError.unavailable.message),
                Spoken("Dictation listening"),
                Spoken("Dictation stopped: audio lost"),
            ]
        )
    }

    @Test func coveredSurfaceSuppressesDictationAnnouncementsUntilUncovered() async {
        let queue = DispatchQueue(
            label: "com.lorenzolfm.lune.tests.voice.bus-covered", qos: .userInitiated)
        var posted: [Spoken] = []
        let bus = AnnouncementBus(deliver: { posted.append($0) })
        let surface = UUID()
        let sheet = UUID()
        bus.uncover(surface)
        bus.uncover(sheet)

        let dictation = makeDictation(queue: queue) { _ in
            CaptureHandle(cancel: {})
        }
        let outbox = Outbox()

        dictation.toggle(into: outbox, announcements: bus, surface: surface)
        await waitUntil { dictation.isListening }
        dictation.stop()
        await drain(queue)
        #expect(posted.isEmpty)

        bus.close(sheet)
        dictation.toggle(into: outbox, announcements: bus, surface: surface)
        await waitUntil { dictation.isListening }
        dictation.stop()
        await drain(queue)
        #expect(posted == [Spoken("Dictation listening"), Spoken("Dictation stopped")])
    }
}
