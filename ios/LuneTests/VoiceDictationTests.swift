import Accessibility
import Dispatch
import Foundation
import Testing

@testable import Lune

@MainActor
struct VoiceDictationTests {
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

    @Test func aRefusedPermissionShowsItsNoticeUntilItIsDismissed() async {
        let refusal = DictationNotice(message: "Speech recognition is off.", opensSettings: true)
        let dictation = VoiceDictation(
            requestSpeech: { refusal }, requestMicrophone: { false })

        dictation.toggle(into: Outbox())
        await waitUntil { dictation.notice != nil }
        #expect(!dictation.isActive)
        #expect(dictation.notice == refusal)

        dictation.clearNotice()
        #expect(dictation.notice == nil)
    }

    @Test func startAndStopReturnWhileAudioWorkIsHeldOffTheMainThread() async {
        let queue = DispatchQueue(
            label: "com.lorenzolfm.lune.tests.voice.offmain", qos: .userInitiated)
        let releaseStart = DispatchSemaphore(value: 0)
        let releaseStop = DispatchSemaphore(value: 0)
        let offMain = LockedBox<[Bool]>([])

        let dictation = makeDictation(queue: queue) { _ in
            offMain.withLock { $0.append(!Thread.isMainThread) }
            releaseStart.wait()
            return CaptureHandle(cancel: {
                offMain.withLock { $0.append(!Thread.isMainThread) }
                releaseStop.wait()
            })
        }
        let outbox = Outbox()

        dictation.toggle(into: outbox)
        await waitUntil { !offMain.withLock { $0.isEmpty } }
        #expect(dictation.state == .starting)

        releaseStart.signal()
        await waitUntil { dictation.isListening }
        #expect(dictation.isListening)

        dictation.stop()
        #expect(dictation.state == .idle)

        releaseStop.signal()
        await drain(queue)
        #expect(offMain.withLock { $0 } == [true, true])
    }

    @Test func rapidStopAndRestartSerializesTeardownBeforeNextStart() async {
        let queue = DispatchQueue(
            label: "com.lorenzolfm.lune.tests.voice.serial", qos: .userInitiated)
        let startCount = LockedBox<Int>(0)
        let events = LockedBox<[String]>([])
        let stopEntered = DispatchSemaphore(value: 0)
        let releaseStop = DispatchSemaphore(value: 0)
        let secondStarted = DispatchSemaphore(value: 0)

        let dictation = makeDictation(queue: queue) { _ in
            let attempt = startCount.withLock { count -> Int in
                count += 1
                return count
            }
            events.withLock { $0.append("start-begin-\(attempt)") }
            events.withLock { $0.append("start-end-\(attempt)") }
            if attempt == 2 {
                secondStarted.signal()
            }
            return CaptureHandle(cancel: {
                events.withLock { $0.append("stop-begin-\(attempt)") }
                if attempt == 1 {
                    stopEntered.signal()
                    releaseStop.wait()
                }
                events.withLock { $0.append("stop-end-\(attempt)") }
            })
        }
        let outbox = Outbox()

        dictation.toggle(into: outbox)
        await waitUntil { dictation.isListening }

        dictation.stop()
        dictation.toggle(into: outbox)

        await signalled(stopEntered)
        try? await Task.sleep(for: .milliseconds(30))
        #expect(!events.withLock { $0.contains("start-begin-2") })

        releaseStop.signal()
        await signalled(secondStarted)
        await waitUntil { dictation.isListening }

        #expect(
            events.withLock { $0 } == [
                "start-begin-1",
                "start-end-1",
                "stop-begin-1",
                "stop-end-1",
                "start-begin-2",
                "start-end-2",
            ]
        )

        dictation.stop()
        await drain(queue)
    }

    @Test func stopDuringInFlightStartCancelsAndCleansUpCapture() async {
        let queue = DispatchQueue(
            label: "com.lorenzolfm.lune.tests.voice.cancel", qos: .userInitiated)
        let startEntered = DispatchSemaphore(value: 0)
        let releaseStart = DispatchSemaphore(value: 0)
        let stopDone = DispatchSemaphore(value: 0)
        let stopCount = LockedBox<Int>(0)

        let dictation = makeDictation(queue: queue) { _ in
            startEntered.signal()
            releaseStart.wait()
            return CaptureHandle(cancel: {
                stopCount.withLock { $0 += 1 }
                stopDone.signal()
            })
        }
        let outbox = Outbox()

        dictation.toggle(into: outbox)
        await signalled(startEntered)
        #expect(dictation.isActive)
        #expect(!dictation.isListening)

        dictation.stop()
        #expect(!dictation.isActive)
        #expect(!dictation.isListening)

        releaseStart.signal()
        await signalled(stopDone)
        await drain(queue)

        #expect(!dictation.isActive)
        #expect(!dictation.isListening)
        #expect(dictation.notice == nil)
        #expect(stopCount.withLock { $0 } == 1)
    }

    @Test func outboxLockDuringInFlightStartStopsCaptureAndStaysIdle() async {
        let queue = DispatchQueue(
            label: "com.lorenzolfm.lune.tests.voice.locked", qos: .userInitiated)
        let startEntered = DispatchSemaphore(value: 0)
        let releaseStart = DispatchSemaphore(value: 0)
        let releaseSend = DispatchSemaphore(value: 0)
        let stopDone = DispatchSemaphore(value: 0)

        let dictation = makeDictation(queue: queue) { _ in
            startEntered.signal()
            releaseStart.wait()
            return CaptureHandle(cancel: {
                stopDone.signal()
            })
        }
        let outbox = Outbox()
        outbox.typed = "draft"

        dictation.toggle(into: outbox)
        await signalled(startEntered)

        let sendTask = Task {
            await outbox.send { _ in
                await signalled(releaseSend)
            }
        }
        await waitUntil { outbox.locked }

        releaseStart.signal()
        await signalled(stopDone)
        await waitUntil { !dictation.isActive }

        #expect(!dictation.isListening)
        #expect(dictation.notice == nil)

        releaseSend.signal()
        let outcome = await sendTask.value
        #expect(outcome == .sent)
    }

    @Test func stopDuringInFlightStartFollowedByRestartKeepsNewSessionActive() async {
        let queue = DispatchQueue(
            label: "com.lorenzolfm.lune.tests.voice.restart", qos: .userInitiated)
        let startCount = LockedBox<Int>(0)
        let stoppedSessions = LockedBox<[Int]>([])
        let firstEntered = DispatchSemaphore(value: 0)
        let releaseFirst = DispatchSemaphore(value: 0)
        let secondStarted = DispatchSemaphore(value: 0)

        let dictation = makeDictation(queue: queue) { _ in
            let attempt = startCount.withLock { count -> Int in
                count += 1
                return count
            }
            if attempt == 1 {
                firstEntered.signal()
                releaseFirst.wait()
            } else {
                secondStarted.signal()
            }
            return CaptureHandle(cancel: {
                stoppedSessions.withLock { $0.append(attempt) }
            })
        }
        let outbox = Outbox()

        dictation.toggle(into: outbox)
        await signalled(firstEntered)

        dictation.stop()
        dictation.toggle(into: outbox)
        releaseFirst.signal()

        await signalled(secondStarted)
        await waitUntil { dictation.isListening }
        await drain(queue)

        #expect(dictation.isListening)
        #expect(stoppedSessions.withLock { $0 } == [1])

        dictation.stop()
        await drain(queue)
        #expect(stoppedSessions.withLock { $0 } == [1, 2])
    }
}

extension VoiceDictationTests {
    @Test func toggleWhileListeningFinishesOffMainAndAcceptsFinalTranscript() async {
        let queue = DispatchQueue(
            label: "com.lorenzolfm.lune.tests.voice.finish", qos: .userInitiated)
        let emitter = LockedBox<AudioCapture.EventHandler?>(nil)
        let finishDone = DispatchSemaphore(value: 0)
        let releaseFinish = DispatchSemaphore(value: 0)
        let events = LockedBox<[String]>([])

        let dictation = makeDictation(queue: queue) { onEvent in
            emitter.withLock { $0 = onEvent }
            return CaptureHandle(
                finish: {
                    events.withLock { $0.append("finish-\(!Thread.isMainThread)") }
                    finishDone.signal()
                    releaseFinish.wait()
                },
                cancel: {
                    events.withLock { $0.append("cancel-\(!Thread.isMainThread)") }
                },
                cancelFinishing: {
                    events.withLock { $0.append("cancelFinishing-\(!Thread.isMainThread)") }
                }
            )
        }
        let outbox = Outbox()
        outbox.typed = "hello"

        dictation.toggle(into: outbox)
        await waitUntil { dictation.isListening }

        dictation.toggle(into: outbox)
        #expect(dictation.state == .finishing)

        await signalled(finishDone)
        try? await Task.sleep(for: .milliseconds(800))
        #expect(dictation.state == .finishing)
        releaseFinish.signal()
        let sendEvent = emitter.withLock { $0 }
        sendEvent?(.transcript("world", isFinal: true))
        #expect(outbox.typed == "hello world")
        #expect(dictation.state == .idle)

        await drain(queue)
        #expect(events.withLock { $0 } == ["finish-true", "cancelFinishing-true"])
    }

    @Test func transcriptsAndStartErrorsPreserveExistingBehavior() async {
        let queue = DispatchQueue(
            label: "com.lorenzolfm.lune.tests.voice.events", qos: .userInitiated)
        let emitter = LockedBox<AudioCapture.EventHandler?>(nil)
        let stopCount = LockedBox<Int>(0)

        let dictation = makeDictation(queue: queue) { onEvent in
            emitter.withLock { $0 = onEvent }
            return CaptureHandle(cancel: {
                stopCount.withLock { $0 += 1 }
            })
        }
        let outbox = Outbox()
        outbox.typed = "hello"

        dictation.toggle(into: outbox)
        await waitUntil { dictation.isListening }

        let sendEvent = emitter.withLock { $0 }
        sendEvent?(.transcript("world", isFinal: false))
        #expect(outbox.typed == "hello world")
        #expect(dictation.isListening)

        sendEvent?(.transcript("world!", isFinal: true))
        #expect(outbox.typed == "hello world!")
        #expect(!dictation.isActive)
        await drain(queue)
        #expect(stopCount.withLock { $0 } == 1)

        let failing = makeDictation(queue: queue) { _ in
            throw VoiceStartError.unavailable
        }
        failing.toggle(into: outbox)
        await waitUntil { failing.notice != nil }
        #expect(!failing.isActive)
        #expect(failing.notice == DictationNotice(message: VoiceStartError.unavailable.message))
    }

    @Test func captureThatFailsBeforeListeningBeginsShowsWhyAndReleasesTheMicrophone() async {
        let queue = DispatchQueue(
            label: "com.lorenzolfm.lune.tests.voice.early-failure", qos: .userInitiated)
        let emitter = LockedBox<AudioCapture.EventHandler?>(nil)
        let startEntered = DispatchSemaphore(value: 0)
        let releaseStart = DispatchSemaphore(value: 0)
        let stopCount = LockedBox<Int>(0)

        let dictation = makeDictation(queue: queue) { onEvent in
            emitter.withLock { $0 = onEvent }
            startEntered.signal()
            releaseStart.wait()
            return CaptureHandle(cancel: {
                stopCount.withLock { $0 += 1 }
            })
        }
        let outbox = Outbox()
        outbox.typed = "hello"

        dictation.toggle(into: outbox)
        await signalled(startEntered)
        let sendEvent = emitter.withLock { $0 }
        sendEvent?(.transcript("world", isFinal: false))
        sendEvent?(.failed("gone"))
        #expect(dictation.state == .starting)

        releaseStart.signal()
        await waitUntil { !dictation.isActive }
        await drain(queue)

        #expect(outbox.typed == "hello world")
        #expect(dictation.notice == DictationNotice(message: "Dictation stopped: gone"))
        #expect(stopCount.withLock { $0 } == 1)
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
        sleeps.resumeAll()
        await Task.yield()

        #expect(posted == [Spoken("Dictation listening")])
        #expect(bus.cue.spoken == Spoken("Dictation listening"))

        dictation.stop()
        await drain(queue)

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
            requestMicrophone: { false },
            announcements: bus,
            surface: surface
        )
        denied.toggle(into: Outbox())
        await waitUntil { denied.notice != nil }
        #expect(posted == [Spoken(refusal.message)])
        #expect(bus.cue.spoken == Spoken(refusal.message))

        let startFailed = VoiceDictation(
            capture: AudioCapture(queue: queue) { _ in
                throw VoiceStartError.unavailable
            },
            requestSpeech: { nil },
            requestMicrophone: { true },
            announcements: bus,
            surface: surface
        )
        startFailed.toggle(into: Outbox())
        await waitUntil { startFailed.notice != nil }
        #expect(posted == [Spoken(refusal.message), Spoken(VoiceStartError.unavailable.message)])

        let emitter = LockedBox<AudioCapture.EventHandler?>(nil)
        let midFailure = VoiceDictation(
            capture: AudioCapture(queue: queue) { onEvent in
                emitter.withLock { $0 = onEvent }
                return CaptureHandle(cancel: {})
            },
            requestSpeech: { nil },
            requestMicrophone: { true },
            announcements: bus,
            surface: surface
        )
        midFailure.toggle(into: Outbox())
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
