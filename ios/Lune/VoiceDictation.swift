import AVFAudio
import Foundation
import Observation
import Speech
import SwiftUI

nonisolated enum DictationState: Equatable, Sendable {
    case idle, starting, listening, finishing
}

nonisolated struct DictationNotice: Equatable, Sendable {
    let message: String
    var opensSettings = false
}

nonisolated private enum VoiceEvent: Sendable {
    case transcript(String, isFinal: Bool)
    case interrupted(String)
    case failed(String)
}

nonisolated private enum VoiceStartError: Error {
    case unavailable, onDeviceUnavailable, invalidAudioFormat

    var message: String {
        switch self {
        case .unavailable:
            "Speech recognition isn't available right now. You can still type your reply."
        case .onDeviceUnavailable:
            "On-device dictation isn't available for this language. You can still type your reply."
        case .invalidAudioFormat:
            "Microphone input isn't available right now. You can still type your reply."
        }
    }
}

nonisolated private struct RunningCapture {
    let engine: AVAudioEngine
    let request: SFSpeechAudioBufferRecognitionRequest
    let task: SFSpeechRecognitionTask
    let observers: [any NSObjectProtocol]

    func finish() {
        stopInput()
        task.finish()
    }

    func cancel() {
        stopInput()
        cancelFinishing()
    }

    func cancelFinishing() {
        task.cancel()
        Self.deactivateSession()
    }

    private func stopInput() {
        observers.forEach(NotificationCenter.default.removeObserver)
        engine.stop()
        engine.inputNode.removeTap(onBus: 0)
        request.endAudio()
    }

    static func deactivateSession() {
        try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
    }
}

nonisolated private final class AudioCapture {
    private enum Stage {
        case stopped
        case recording(RunningCapture)
        case finishing(RunningCapture)
    }

    private var stage: Stage = .stopped

    deinit { cancel() }

    func start(onEvent: @escaping @Sendable @MainActor (VoiceEvent) -> Void) throws {
        cancel()
        let recognizer = try makeRecognizer()
        let session = AVAudioSession.sharedInstance()
        try session.setCategory(.record, mode: .measurement, options: .duckOthers)
        try session.setActive(true, options: .notifyOthersOnDeactivation)
        do {
            stage = .recording(try startCapture(recognizer: recognizer, onEvent: onEvent))
        } catch {
            RunningCapture.deactivateSession()
            throw error
        }
    }

    func finish() {
        guard case .recording(let running) = stage else { return }
        stage = .finishing(running)
        running.finish()
    }

    func cancel() {
        switch stage {
        case .stopped: return
        case .recording(let running): running.cancel()
        case .finishing(let running): running.cancelFinishing()
        }
        stage = .stopped
    }

    private func startCapture(
        recognizer: SFSpeechRecognizer,
        onEvent: @escaping @Sendable @MainActor (VoiceEvent) -> Void
    ) throws -> RunningCapture {
        let engine = AVAudioEngine()
        let inputNode = engine.inputNode
        let format = inputNode.outputFormat(forBus: 0)
        guard format.sampleRate > 0, format.channelCount > 0 else {
            throw VoiceStartError.invalidAudioFormat
        }
        let request = SFSpeechAudioBufferRecognitionRequest()
        request.shouldReportPartialResults = true
        request.requiresOnDeviceRecognition = true
        let task = makeTask(recognizer: recognizer, request: request, onEvent: onEvent)
        inputNode.removeTap(onBus: 0)
        inputNode.installTap(onBus: 0, bufferSize: 1024, format: format) { buffer, _ in
            request.append(buffer)
        }
        engine.prepare()
        do {
            try engine.start()
        } catch {
            engine.stop()
            inputNode.removeTap(onBus: 0)
            request.endAudio()
            task.cancel()
            throw error
        }
        let observers = makeObservers(engine: engine, onEvent: onEvent)
        return RunningCapture(engine: engine, request: request, task: task, observers: observers)
    }

    private func makeTask(
        recognizer: SFSpeechRecognizer,
        request: SFSpeechAudioBufferRecognitionRequest,
        onEvent: @escaping @Sendable @MainActor (VoiceEvent) -> Void
    ) -> SFSpeechRecognitionTask {
        recognizer.recognitionTask(with: request) { result, error in
            let transcript = result.map { ($0.bestTranscription.formattedString, $0.isFinal) }
            let failure = error?.localizedDescription
            guard transcript != nil || failure != nil else { return }
            let isFinal = transcript?.1 ?? false
            Task { @MainActor in
                if let transcript { onEvent(.transcript(transcript.0, isFinal: isFinal)) }
                if let failure, !isFinal { onEvent(.failed(failure)) }
            }
        }
    }

    private func makeRecognizer() throws -> SFSpeechRecognizer {
        guard let recognizer = SFSpeechRecognizer(locale: .current), recognizer.isAvailable else {
            throw VoiceStartError.unavailable
        }
        guard recognizer.supportsOnDeviceRecognition else {
            throw VoiceStartError.onDeviceUnavailable
        }
        return recognizer
    }

    private func makeObservers(
        engine: AVAudioEngine,
        onEvent: @escaping @Sendable @MainActor (VoiceEvent) -> Void
    ) -> [any NSObjectProtocol] {
        let center = NotificationCenter.default
        let interruption = center.addObserver(
            forName: AVAudioSession.interruptionNotification,
            object: AVAudioSession.sharedInstance(), queue: nil
        ) { notification in
            guard
                let rawType = notification.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt,
                AVAudioSession.InterruptionType(rawValue: rawType) == .began
            else { return }
            Task { @MainActor in
                onEvent(.interrupted("Dictation stopped because audio was interrupted."))
            }
        }
        let configuration = center.addObserver(
            forName: .AVAudioEngineConfigurationChange, object: engine, queue: nil
        ) { _ in
            Task { @MainActor in
                onEvent(.interrupted("Dictation stopped because the audio device changed."))
            }
        }
        return [interruption, configuration]
    }
}

@Observable
final class VoiceDictation {
    private enum Phase {
        case idle(notice: DictationNotice?)
        case starting(id: UInt64, task: Task<Void, Never>)
        case listening(id: UInt64, capture: AudioCapture, baseText: String)
        case finishing(
            id: UInt64, capture: AudioCapture, baseText: String, timeout: Task<Void, Never>)
    }

    private var phase: Phase = .idle(notice: nil)
    private var nextSessionID: UInt64 = 0

    var state: DictationState {
        switch phase {
        case .idle: .idle
        case .starting: .starting
        case .listening: .listening
        case .finishing: .finishing
        }
    }

    var isListening: Bool { state == .listening }
    var isActive: Bool { state != .idle }

    var notice: DictationNotice? {
        if case .idle(let notice) = phase { notice } else { nil }
    }

    func toggle(into outbox: Outbox) {
        switch phase {
        case .idle: start(into: outbox)
        case .starting, .finishing: stop()
        case .listening(let sessionID, let capture, let baseText):
            beginFinish(sessionID: sessionID, capture: capture, baseText: baseText)
        }
    }

    func stop() { endCapture(notice: nil) }

    func clearNotice() {
        if case .idle = phase { phase = .idle(notice: nil) }
    }

    private func isStarting(_ sessionID: UInt64) -> Bool {
        if case .starting(let activeID, _) = phase, activeID == sessionID { true } else { false }
    }

    private func start(into outbox: Outbox) {
        precondition(!isActive)
        precondition(!outbox.locked)
        nextSessionID += 1
        let sessionID = nextSessionID
        let task = Task { [weak self] in
            let speechNotice = await Self.ensureSpeechAuthorization()
            guard !Task.isCancelled, let self, self.isStarting(sessionID) else { return }
            if let speechNotice {
                self.failStart(speechNotice)
                return
            }
            let micAllowed = await Self.ensureMicrophonePermission()
            guard !Task.isCancelled, self.isStarting(sessionID) else { return }
            guard micAllowed else {
                let message =
                    "Microphone access is turned off. Enable it in Settings or type your reply."
                self.failStart(DictationNotice(message: message, opensSettings: true))
                return
            }
            self.beginCapture(sessionID: sessionID, into: outbox)
        }
        phase = .starting(id: sessionID, task: task)
    }

    private func failStart(_ notice: DictationNotice) {
        phase = .idle(notice: notice)
        AccessibilityNotification.Announcement(notice.message).post()
    }

    private func beginCapture(sessionID: UInt64, into outbox: Outbox) {
        precondition(isStarting(sessionID))
        guard !outbox.locked else {
            endCapture(notice: nil)
            return
        }
        let capture = AudioCapture()
        do {
            try capture.start { [weak self] event in
                self?.handle(event, sessionID: sessionID, into: outbox)
            }
            phase = .listening(id: sessionID, capture: capture, baseText: outbox.typed)
            precondition(isListening)
            AccessibilityNotification.Announcement("Dictation listening").post()
        } catch let error as VoiceStartError {
            capture.cancel()
            failStart(DictationNotice(message: error.message))
        } catch {
            capture.cancel()
            let detail = error.localizedDescription
            failStart(
                DictationNotice(
                    message: "Dictation couldn't start (\(detail)). You can still type your reply.")
            )
        }
    }

    private func beginFinish(sessionID: UInt64, capture: AudioCapture, baseText: String) {
        capture.finish()
        let timeout = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(600))
            guard !Task.isCancelled, let self else { return }
            if case .finishing(let activeID, _, _, _) = self.phase, activeID == sessionID {
                self.endCapture(notice: nil)
            }
        }
        phase = .finishing(id: sessionID, capture: capture, baseText: baseText, timeout: timeout)
    }

    private func activeSession(_ sessionID: UInt64) -> (String, Bool)? {
        switch phase {
        case .listening(let id, _, let base) where id == sessionID: (base, false)
        case .finishing(let id, _, let base, _) where id == sessionID: (base, true)
        default: nil
        }
    }

    private func handle(_ event: VoiceEvent, sessionID: UInt64, into outbox: Outbox) {
        guard let (baseText, isFinishing) = activeSession(sessionID) else { return }
        guard !outbox.locked else {
            endCapture(notice: nil)
            return
        }
        switch event {
        case .transcript(let spoken, let isFinal):
            let lostWords = isFinal && spoken.isEmpty
            if !lostWords { outbox.typed = Self.merged(base: baseText, spoken: spoken) }
            if isFinal { endCapture(notice: nil) }
        case .interrupted(let message):
            endCapture(notice: isFinishing ? nil : DictationNotice(message: message))
        case .failed(let message):
            let notice =
                isFinishing ? nil : DictationNotice(message: "Dictation stopped: \(message)")
            endCapture(notice: notice)
        }
    }

    private func endCapture(notice: DictationNotice?) {
        switch phase {
        case .idle: return
        case .starting(_, let task): task.cancel()
        case .listening(_, let capture, _): capture.cancel()
        case .finishing(_, let capture, _, let timeout):
            timeout.cancel()
            capture.cancel()
        }
        phase = .idle(notice: notice)
        AccessibilityNotification.Announcement(notice?.message ?? "Dictation stopped").post()
    }

    private static func merged(base: String, spoken: String) -> String {
        if base.isEmpty { return spoken }
        if spoken.isEmpty { return base }
        return base.last?.isWhitespace == true ? base + spoken : "\(base) \(spoken)"
    }

    nonisolated private static func speechNotice(
        for status: SFSpeechRecognizerAuthorizationStatus
    ) -> DictationNotice? {
        switch status {
        case .authorized: nil
        case .restricted:
            DictationNotice(
                message:
                    "Speech recognition is restricted on this device. You can still type your reply."
            )
        case .denied, .notDetermined:
            DictationNotice(
                message:
                    "Speech recognition is turned off. Enable it in Settings or type your reply.",
                opensSettings: true)
        @unknown default:
            DictationNotice(
                message:
                    "Speech recognition isn't available right now. You can still type your reply.")
        }
    }

    nonisolated private static func ensureSpeechAuthorization() async -> DictationNotice? {
        let current = SFSpeechRecognizer.authorizationStatus()
        guard current == .notDetermined else { return speechNotice(for: current) }
        let requested = await withCheckedContinuation { continuation in
            SFSpeechRecognizer.requestAuthorization { continuation.resume(returning: $0) }
        }
        return speechNotice(for: requested)
    }

    nonisolated private static func ensureMicrophonePermission() async -> Bool {
        switch AVAudioApplication.shared.recordPermission {
        case .granted: true
        case .denied: false
        case .undetermined: await AVAudioApplication.requestRecordPermission()
        @unknown default: false
        }
    }
}
