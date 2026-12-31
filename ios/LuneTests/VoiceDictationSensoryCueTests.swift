import AVFAudio
import Dispatch
import Foundation
import SwiftUI
import Testing

@testable import Lune

@MainActor
struct VoiceDictationSensoryCueTests {
    private func silentBus() -> AnnouncementBus {
        AnnouncementBus(deliver: { _ in })
    }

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

    @Test func sensoryCueKindsMapToOutcomeSpecificSensoryFeedback() {
        #expect(DictationSensoryCue().kind == nil)
        #expect(DictationSensoryCue.Kind.listening.sensoryFeedback == .impact(weight: .light))
        #expect(DictationSensoryCue.Kind.stopped.sensoryFeedback == .impact(weight: .light))
        #expect(DictationSensoryCue.Kind.error.sensoryFeedback == .error)
    }

    @Test func recordingSessionLetsHapticsPlay() throws {
        let session = AVAudioSession.sharedInstance()
        try session.setAllowHapticsAndSystemSoundsDuringRecording(false)
        try AudioCapture.configure(session)
        #expect(session.allowHapticsAndSystemSoundsDuringRecording)
    }

    @Test func startingDoesNotEmitCueUntilListeningAndIdleStopIsSilent() async {
        let queue = DispatchQueue(
            label: "com.lorenzolfm.lune.tests.voice.cue.lifecycle", qos: .userInitiated)
        let startEntered = DispatchSemaphore(value: 0)
        let releaseStart = DispatchSemaphore(value: 0)

        let dictation = makeDictation(queue: queue) { _ in
            startEntered.signal()
            releaseStart.wait()
            return CaptureHandle(cancel: {})
        }
        let outbox = Outbox()

        dictation.stop()
        #expect(dictation.sensoryCue == DictationSensoryCue())

        dictation.toggle(into: outbox, announcements: silentBus())
        await signalled(startEntered)
        #expect(dictation.state == .starting)
        #expect(dictation.sensoryCue == DictationSensoryCue())

        releaseStart.signal()
        await waitUntil { dictation.isListening }
        #expect(dictation.sensoryCue.kind == .listening)
        #expect(dictation.sensoryCue.count == 1)

        dictation.stop()
        await drain(queue)
        #expect(dictation.sensoryCue.kind == .stopped)
        #expect(dictation.sensoryCue.count == 2)

        dictation.stop()
        #expect(dictation.sensoryCue.kind == .stopped)
        #expect(dictation.sensoryCue.count == 2)
    }

    @Test func cleanStopsFromCancelledStartingAndFinishingEachEmitStopped() async {
        let queue = DispatchQueue(
            label: "com.lorenzolfm.lune.tests.voice.cue.clean-stops", qos: .userInitiated)
        let startEntered = DispatchSemaphore(value: 0)
        let releaseStart = DispatchSemaphore(value: 0)
        let emitter = LockedBox<AudioCapture.EventHandler?>(nil)
        let attempt = LockedBox<Int>(0)

        let dictation = makeDictation(queue: queue) { onEvent in
            emitter.withLock { $0 = onEvent }
            let count = attempt.withLock { value -> Int in
                value += 1
                return value
            }
            if count == 1 {
                startEntered.signal()
                releaseStart.wait()
            }
            return CaptureHandle(cancel: {})
        }
        let outbox = Outbox()
        let bus = silentBus()

        dictation.toggle(into: outbox, announcements: bus)
        await signalled(startEntered)
        dictation.stop()
        releaseStart.signal()
        await drain(queue)
        #expect(dictation.sensoryCue.kind == .stopped)
        #expect(dictation.sensoryCue.count == 1)

        dictation.toggle(into: outbox, announcements: bus)
        await waitUntil { dictation.isListening }
        #expect(dictation.sensoryCue.kind == .listening)
        #expect(dictation.sensoryCue.count == 2)

        dictation.finish()
        #expect(dictation.state == .finishing)
        #expect(dictation.sensoryCue.kind == .listening)
        #expect(dictation.sensoryCue.count == 2)

        emitter.withLock { $0 }?(.transcript("done", isFinal: true))
        await waitUntil { !dictation.isActive }
        await drain(queue)
        #expect(dictation.sensoryCue.kind == .stopped)
        #expect(dictation.sensoryCue.count == 3)
    }

    @Test func consecutivePermissionRefusalsIncrementCueCounterAndEmitErrorEachTime() async {
        let refusal = DictationNotice(message: "Speech recognition is off.", opensSettings: true)
        let speechDenied = VoiceDictation(
            requestSpeech: { refusal },
            requestMicrophone: { false }
        )
        let outbox = Outbox()
        let bus = silentBus()

        speechDenied.toggle(into: outbox, announcements: bus)
        await waitUntil { speechDenied.notice != nil }
        let firstSpeechCue = speechDenied.sensoryCue
        #expect(firstSpeechCue.kind == .error)
        #expect(firstSpeechCue.count == 1)

        speechDenied.toggle(into: outbox, announcements: bus)
        await waitUntil { speechDenied.sensoryCue != firstSpeechCue }
        #expect(speechDenied.sensoryCue.kind == .error)
        #expect(speechDenied.sensoryCue.count == 2)

        let micDenied = VoiceDictation(
            requestSpeech: { nil },
            requestMicrophone: { false }
        )

        micDenied.toggle(into: outbox, announcements: bus)
        await waitUntil { micDenied.notice != nil }
        let firstMicCue = micDenied.sensoryCue
        #expect(firstMicCue.kind == .error)
        #expect(firstMicCue.count == 1)

        micDenied.toggle(into: outbox, announcements: bus)
        await waitUntil { micDenied.sensoryCue != firstMicCue }
        #expect(micDenied.sensoryCue.kind == .error)
        #expect(micDenied.sensoryCue.count == 2)
    }
}

extension VoiceDictationSensoryCueTests {
    @Test func audioCaptureStartFailureEmitsErrorCue() async {
        let queue = DispatchQueue(
            label: "com.lorenzolfm.lune.tests.voice.cue.start-error", qos: .userInitiated)
        let dictation = makeDictation(queue: queue) { _ in
            throw VoiceStartError.unavailable
        }

        dictation.toggle(into: Outbox(), announcements: silentBus())
        await waitUntil { dictation.notice != nil }
        #expect(!dictation.isActive)
        #expect(dictation.sensoryCue.kind == .error)
        #expect(dictation.sensoryCue.count == 1)
    }

    @Test func earlyFailureAndInterruptionBeforeListeningEmitErrorCue() async {
        let queue = DispatchQueue(
            label: "com.lorenzolfm.lune.tests.voice.cue.early", qos: .userInitiated)
        let emitter = LockedBox<AudioCapture.EventHandler?>(nil)
        let startEntered = DispatchSemaphore(value: 0)
        let releaseStart = DispatchSemaphore(value: 0)

        let dictation = makeDictation(queue: queue) { onEvent in
            emitter.withLock { $0 = onEvent }
            startEntered.signal()
            releaseStart.wait()
            return CaptureHandle(cancel: {})
        }
        let outbox = Outbox()
        let bus = silentBus()

        dictation.toggle(into: outbox, announcements: bus)
        await signalled(startEntered)
        emitter.withLock { $0 }?(.failed("gone"))
        #expect(dictation.sensoryCue == DictationSensoryCue())

        releaseStart.signal()
        await waitUntil { !dictation.isActive }
        await drain(queue)
        #expect(dictation.sensoryCue.kind == .error)
        #expect(dictation.sensoryCue.count == 2)

        dictation.toggle(into: outbox, announcements: bus)
        await signalled(startEntered)
        emitter.withLock { $0 }?(.interrupted("Audio interrupted"))

        releaseStart.signal()
        await waitUntil { !dictation.isActive }
        await drain(queue)
        #expect(dictation.sensoryCue.kind == .error)
        #expect(dictation.sensoryCue.count == 4)
    }

    @Test func midRecordingInterruptionAndFailureEmitErrorWhileFinishingEmitsStopped() async {
        let queue = DispatchQueue(
            label: "com.lorenzolfm.lune.tests.voice.cue.mid-error", qos: .userInitiated)
        let emitter = LockedBox<AudioCapture.EventHandler?>(nil)

        let dictation = makeDictation(queue: queue) { onEvent in
            emitter.withLock { $0 = onEvent }
            return CaptureHandle(cancel: {})
        }
        let outbox = Outbox()
        let bus = silentBus()

        dictation.toggle(into: outbox, announcements: bus)
        await waitUntil { dictation.isListening }
        #expect(dictation.sensoryCue.kind == .listening)
        #expect(dictation.sensoryCue.count == 1)

        emitter.withLock { $0 }?(.interrupted("Audio interrupted"))
        await waitUntil { !dictation.isActive }
        await drain(queue)
        #expect(dictation.sensoryCue.kind == .error)
        #expect(dictation.sensoryCue.count == 2)

        dictation.toggle(into: outbox, announcements: bus)
        await waitUntil { dictation.isListening }
        #expect(dictation.sensoryCue.kind == .listening)
        #expect(dictation.sensoryCue.count == 3)

        emitter.withLock { $0 }?(.failed("audio lost"))
        await waitUntil { !dictation.isActive }
        await drain(queue)
        #expect(dictation.sensoryCue.kind == .error)
        #expect(dictation.sensoryCue.count == 4)

        dictation.toggle(into: outbox, announcements: bus)
        await waitUntil { dictation.isListening }
        dictation.finish()
        emitter.withLock { $0 }?(.interrupted("Audio interrupted"))
        await waitUntil { !dictation.isActive }
        await drain(queue)
        #expect(dictation.notice == nil)
        #expect(dictation.sensoryCue.kind == .stopped)
        #expect(dictation.sensoryCue.count == 6)
    }
}
