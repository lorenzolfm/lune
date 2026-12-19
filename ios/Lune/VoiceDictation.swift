import AVFAudio
import Foundation
import Observation
import Speech

nonisolated private enum VoiceEvent: Sendable {
    case transcript(String, isFinal: Bool)
    case interrupted(String)
    case failed(String)
}

nonisolated private enum SpeechAuthorization: Sendable {
    case authorized
    case denied(String)
}

nonisolated private enum VoiceStartError: Error {
    case unavailable
    case onDeviceUnavailable
    case invalidAudioFormat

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

    func stop() {
        for observer in observers {
            NotificationCenter.default.removeObserver(observer)
        }
        engine.stop()
        engine.inputNode.removeTap(onBus: 0)
        request.endAudio()
        task.cancel()
        try? AVAudioSession.sharedInstance().setActive(
            false, options: .notifyOthersOnDeactivation)
    }
}

nonisolated private final class AudioCapture {
    private var running: RunningCapture?

    deinit {
        stop()
    }

    func start(
        onEvent: @escaping @Sendable @MainActor (VoiceEvent) -> Void
    ) throws {
        stop()
        precondition(running == nil)
        let recognizer = try makeRecognizer()
        try activateSession()
        do {
            running = try startCapture(recognizer: recognizer, onEvent: onEvent)
            precondition(running != nil)
        } catch {
            try? AVAudioSession.sharedInstance().setActive(
                false, options: .notifyOthersOnDeactivation)
            throw error
        }
    }

    func stop() {
        running?.stop()
        running = nil
        precondition(running == nil)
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
            let transcript = result.map {
                (text: $0.bestTranscription.formattedString, isFinal: $0.isFinal)
            }
            let failure = error?.localizedDescription
            guard transcript != nil || failure != nil else { return }
            let isFinal = transcript?.isFinal ?? false
            Task { @MainActor in
                if let transcript {
                    onEvent(.transcript(transcript.text, isFinal: transcript.isFinal))
                }
                if let failure, !isFinal {
                    onEvent(.failed(failure))
                }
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

    private func activateSession() throws {
        let session = AVAudioSession.sharedInstance()
        try session.setCategory(.record, mode: .measurement, options: .duckOthers)
        try session.setActive(true, options: .notifyOthersOnDeactivation)
    }

    private func makeObservers(
        engine: AVAudioEngine,
        onEvent: @escaping @Sendable @MainActor (VoiceEvent) -> Void
    ) -> [any NSObjectProtocol] {
        let center = NotificationCenter.default
        let interruption = center.addObserver(
            forName: AVAudioSession.interruptionNotification,
            object: AVAudioSession.sharedInstance(),
            queue: nil
        ) { notification in
            guard
                let rawType = notification.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt,
                let type = AVAudioSession.InterruptionType(rawValue: rawType),
                type == .began
            else {
                return
            }
            Task { @MainActor in
                onEvent(.interrupted("Dictation stopped because audio was interrupted."))
            }
        }
        let configuration = center.addObserver(
            forName: .AVAudioEngineConfigurationChange,
            object: engine,
            queue: nil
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
        case idle(notice: String?)
        case starting(id: UInt64, task: Task<Void, Never>)
        case listening(id: UInt64, capture: AudioCapture, baseText: String)
    }

    private var phase: Phase = .idle(notice: nil)
    private var nextSessionID: UInt64 = 0

    var isListening: Bool {
        if case .listening = phase { true } else { false }
    }

    var isActive: Bool {
        switch phase {
        case .idle: false
        case .starting, .listening: true
        }
    }

    var notice: String? {
        if case .idle(let notice) = phase { notice } else { nil }
    }

    func toggle(into outbox: Outbox) {
        switch phase {
        case .idle:
            start(into: outbox)
        case .starting, .listening:
            stop()
        }
    }

    func stop() {
        switch phase {
        case .idle:
            return
        case .starting(_, let task):
            task.cancel()
            phase = .idle(notice: nil)
        case .listening(_, let capture, _):
            capture.stop()
            phase = .idle(notice: nil)
        }
    }

    func clearNotice() {
        if case .idle = phase {
            phase = .idle(notice: nil)
        }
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
            let speech = await Self.ensureSpeechAuthorization()
            guard !Task.isCancelled, let self, self.isStarting(sessionID) else { return }
            switch speech {
            case .authorized:
                break
            case .denied(let message):
                self.phase = .idle(notice: message)
                return
            }
            let micAllowed = await Self.ensureMicrophonePermission()
            guard !Task.isCancelled, self.isStarting(sessionID) else { return }
            guard micAllowed else {
                self.phase = .idle(
                    notice:
                        "Microphone access is turned off. Enable it in Settings or type your reply."
                )
                return
            }
            self.beginCapture(sessionID: sessionID, into: outbox)
        }
        phase = .starting(id: sessionID, task: task)
    }

    private func beginCapture(sessionID: UInt64, into outbox: Outbox) {
        precondition(isStarting(sessionID))
        guard !outbox.locked else {
            phase = .idle(notice: nil)
            return
        }
        let capture = AudioCapture()
        do {
            try capture.start { [weak self] event in
                self?.handle(event, sessionID: sessionID, into: outbox)
            }
            phase = .listening(id: sessionID, capture: capture, baseText: outbox.typed)
            precondition(isListening)
        } catch let error as VoiceStartError {
            capture.stop()
            phase = .idle(notice: error.message)
        } catch {
            capture.stop()
            let detail = error.localizedDescription
            phase = .idle(
                notice: "Dictation couldn't start (\(detail)). You can still type your reply."
            )
        }
    }

    private func handle(_ event: VoiceEvent, sessionID: UInt64, into outbox: Outbox) {
        guard case .listening(let activeID, _, let baseText) = phase, activeID == sessionID else {
            return
        }
        guard !outbox.locked else {
            endCapture(notice: nil)
            return
        }
        switch event {
        case .transcript(let spoken, let isFinal):
            outbox.typed = Self.merged(base: baseText, spoken: spoken)
            if isFinal {
                endCapture(notice: nil)
            }
        case .interrupted(let message):
            endCapture(notice: message)
        case .failed(let message):
            endCapture(notice: "Dictation stopped: \(message)")
        }
    }

    private func endCapture(notice: String?) {
        if case .listening(_, let capture, _) = phase {
            capture.stop()
        }
        phase = .idle(notice: notice)
    }

    private static func merged(base: String, spoken: String) -> String {
        if base.isEmpty {
            return spoken
        }
        if spoken.isEmpty {
            return base
        }
        if base.last?.isWhitespace == true {
            return base + spoken
        }
        return "\(base) \(spoken)"
    }

    nonisolated private static func speechAuthorization(
        for status: SFSpeechRecognizerAuthorizationStatus
    ) -> SpeechAuthorization {
        switch status {
        case .authorized:
            .authorized
        case .restricted:
            .denied(
                "Speech recognition is restricted on this device. You can still type your reply."
            )
        case .denied, .notDetermined:
            .denied(
                "Speech recognition is turned off. Enable it in Settings or type your reply."
            )
        @unknown default:
            .denied(
                "Speech recognition isn't available right now. You can still type your reply."
            )
        }
    }

    nonisolated private static func ensureSpeechAuthorization() async -> SpeechAuthorization {
        let current = SFSpeechRecognizer.authorizationStatus()
        guard current == .notDetermined else { return speechAuthorization(for: current) }
        let requested = await withCheckedContinuation { continuation in
            SFSpeechRecognizer.requestAuthorization { status in
                continuation.resume(returning: status)
            }
        }
        return speechAuthorization(for: requested)
    }

    nonisolated private static func ensureMicrophonePermission() async -> Bool {
        switch AVAudioApplication.shared.recordPermission {
        case .granted:
            return true
        case .denied:
            return false
        case .undetermined:
            return await AVAudioApplication.requestRecordPermission()
        @unknown default:
            return false
        }
    }
}
