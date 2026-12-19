import AVFAudio
import Dispatch
import Foundation
import Observation
import Speech

nonisolated enum VoiceEvent: Sendable {
    case transcript(String, isFinal: Bool)
    case interrupted(String)
    case failed(String)
}

nonisolated enum SpeechAuthorization: Sendable {
    case authorized
    case denied(String)
}

nonisolated enum VoiceStartError: Error {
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

nonisolated private struct RunningCapture: @unchecked Sendable {
    let engine: AVAudioEngine
    let request: SFSpeechAudioBufferRecognitionRequest
    let task: SFSpeechRecognitionTask
    let observers: [any NSObjectProtocol]

    func stop() {
        observers.forEach(NotificationCenter.default.removeObserver)
        engine.stop()
        engine.inputNode.removeTap(onBus: 0)
        request.endAudio()
        task.cancel()
        try? AVAudioSession.sharedInstance().setActive(
            false, options: .notifyOthersOnDeactivation)
    }
}

nonisolated final class AudioCapture: @unchecked Sendable {
    typealias EventHandler = @Sendable @MainActor (VoiceEvent) -> Void
    typealias StopRunning = @Sendable () -> Void
    typealias StartSession = @Sendable (@escaping EventHandler) throws -> StopRunning

    private static let sharedQueue = DispatchQueue(
        label: "com.lorenzolfm.lune.voice-dictation", qos: .userInitiated)

    private let queue: DispatchQueue
    private let startSession: StartSession
    private var running: (sessionID: UInt64, stop: StopRunning)?

    init(
        queue: DispatchQueue = AudioCapture.sharedQueue,
        startSession: @escaping StartSession = AudioCapture.liveStart
    ) {
        self.queue = queue
        self.startSession = startSession
    }

    deinit {
        guard let active = running else { return }
        running = nil
        let stopRunning = active.stop
        queue.async { stopRunning() }
    }

    func start(sessionID: UInt64, onEvent: @escaping EventHandler) async throws {
        try await withCheckedThrowingContinuation { continuation in
            queue.async {
                do {
                    try self.startOnQueue(sessionID: sessionID, onEvent: onEvent)
                    continuation.resume()
                } catch {
                    continuation.resume(throwing: error)
                }
            }
        }
    }

    func stop(sessionID: UInt64? = nil) {
        queue.async { self.stopOnQueue(sessionID: sessionID) }
    }

    private func startOnQueue(sessionID: UInt64, onEvent: @escaping EventHandler) throws {
        stopOnQueue(sessionID: nil)
        precondition(running == nil)
        let stopRunning = try startSession(onEvent)
        running = (sessionID: sessionID, stop: stopRunning)
    }

    private func stopOnQueue(sessionID: UInt64?) {
        guard let active = running else { return }
        if let sessionID, active.sessionID != sessionID { return }
        running = nil
        active.stop()
    }

    private static func liveStart(onEvent: @escaping EventHandler) throws -> StopRunning {
        let recognizer = try makeRecognizer()
        try activateSession()
        do {
            let active = try startCapture(recognizer: recognizer, onEvent: onEvent)
            return { active.stop() }
        } catch {
            try? AVAudioSession.sharedInstance().setActive(
                false, options: .notifyOthersOnDeactivation)
            throw error
        }
    }

    private static func startCapture(
        recognizer: SFSpeechRecognizer,
        onEvent: @escaping EventHandler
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

    private static func makeTask(
        recognizer: SFSpeechRecognizer,
        request: SFSpeechAudioBufferRecognitionRequest,
        onEvent: @escaping EventHandler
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
                if let failure, !isFinal { onEvent(.failed(failure)) }
            }
        }
    }

    private static func makeRecognizer() throws -> SFSpeechRecognizer {
        guard let recognizer = SFSpeechRecognizer(locale: .current), recognizer.isAvailable else {
            throw VoiceStartError.unavailable
        }
        guard recognizer.supportsOnDeviceRecognition else {
            throw VoiceStartError.onDeviceUnavailable
        }
        return recognizer
    }

    private static func activateSession() throws {
        let session = AVAudioSession.sharedInstance()
        try session.setCategory(.record, mode: .measurement, options: .duckOthers)
        try session.setActive(true, options: .notifyOthersOnDeactivation)
    }

    private static func makeObservers(
        engine: AVAudioEngine,
        onEvent: @escaping EventHandler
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
        case idle(notice: String?)
        case starting(id: UInt64, task: Task<Void, Never>)
        case listening(id: UInt64, baseText: String)
    }

    private let capture: AudioCapture
    private let requestSpeech: @Sendable () async -> SpeechAuthorization
    private let requestMicrophone: @Sendable () async -> Bool
    private var phase: Phase = .idle(notice: nil)
    private var nextSessionID: UInt64 = 0

    init(
        capture: AudioCapture = AudioCapture(),
        requestSpeech: @escaping @Sendable () async -> SpeechAuthorization =
            VoiceDictation.ensureSpeechAuthorization,
        requestMicrophone: @escaping @Sendable () async -> Bool =
            VoiceDictation.ensureMicrophonePermission
    ) {
        self.capture = capture
        self.requestSpeech = requestSpeech
        self.requestMicrophone = requestMicrophone
    }

    var isListening: Bool { if case .listening = phase { true } else { false } }

    var isActive: Bool { if case .idle = phase { false } else { true } }

    var notice: String? { if case .idle(let notice) = phase { notice } else { nil } }

    func toggle(into outbox: Outbox) {
        switch phase {
        case .idle: start(into: outbox)
        case .starting, .listening: stop()
        }
    }

    func stop() {
        switch phase {
        case .idle: return
        case .starting(_, let task):
            task.cancel()
            capture.stop()
            phase = .idle(notice: nil)
        case .listening:
            capture.stop()
            phase = .idle(notice: nil)
        }
    }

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
        let speechCheck = requestSpeech
        let micCheck = requestMicrophone
        let task = Task { [weak self] in
            let speech = await speechCheck()
            guard !Task.isCancelled, let self, self.isStarting(sessionID) else { return }
            if case .denied(let message) = speech {
                self.phase = .idle(notice: message)
                return
            }
            let micAllowed = await micCheck()
            guard !Task.isCancelled, self.isStarting(sessionID) else { return }
            guard micAllowed else {
                self.phase = .idle(
                    notice:
                        "Microphone access is turned off. Enable it in Settings or type your reply."
                )
                return
            }
            await self.beginCapture(sessionID: sessionID, into: outbox)
        }
        phase = .starting(id: sessionID, task: task)
    }

    private func beginCapture(sessionID: UInt64, into outbox: Outbox) async {
        guard !Task.isCancelled, isStarting(sessionID) else { return }
        guard !outbox.locked else {
            phase = .idle(notice: nil)
            return
        }
        do {
            try await capture.start(sessionID: sessionID) { [weak self] event in
                self?.handle(event, sessionID: sessionID, into: outbox)
            }
            guard !Task.isCancelled, isStarting(sessionID) else {
                capture.stop(sessionID: sessionID)
                return
            }
            guard !outbox.locked else {
                capture.stop(sessionID: sessionID)
                phase = .idle(notice: nil)
                return
            }
            phase = .listening(id: sessionID, baseText: outbox.typed)
            precondition(isListening)
        } catch {
            capture.stop(sessionID: sessionID)
            guard !Task.isCancelled, isStarting(sessionID) else { return }
            let message =
                (error as? VoiceStartError)?.message
                ?? "Dictation couldn't start (\(error.localizedDescription)). You can still type your reply."
            phase = .idle(notice: message)
        }
    }

    private func handle(_ event: VoiceEvent, sessionID: UInt64, into outbox: Outbox) {
        guard case .listening(let activeID, let baseText) = phase, activeID == sessionID else {
            return
        }
        guard !outbox.locked else {
            endCapture(notice: nil)
            return
        }
        switch event {
        case .transcript(let spoken, let isFinal):
            outbox.typed = Self.merged(base: baseText, spoken: spoken)
            if isFinal { endCapture(notice: nil) }
        case .interrupted(let message): endCapture(notice: message)
        case .failed(let message): endCapture(notice: "Dictation stopped: \(message)")
        }
    }

    private func endCapture(notice: String?) {
        if case .listening = phase { capture.stop() }
        phase = .idle(notice: notice)
    }

    private static func merged(base: String, spoken: String) -> String {
        if base.isEmpty { return spoken }
        if spoken.isEmpty { return base }
        if base.last?.isWhitespace == true { return base + spoken }
        return "\(base) \(spoken)"
    }

    nonisolated private static func speechAuthorization(
        for status: SFSpeechRecognizerAuthorizationStatus
    ) -> SpeechAuthorization {
        switch status {
        case .authorized: .authorized
        case .restricted:
            .denied(
                "Speech recognition is restricted on this device. You can still type your reply.")
        case .denied, .notDetermined:
            .denied("Speech recognition is turned off. Enable it in Settings or type your reply.")
        @unknown default:
            .denied("Speech recognition isn't available right now. You can still type your reply.")
        }
    }

    nonisolated private static func ensureSpeechAuthorization() async -> SpeechAuthorization {
        let current = SFSpeechRecognizer.authorizationStatus()
        guard current == .notDetermined else { return speechAuthorization(for: current) }
        let requested = await withCheckedContinuation { continuation in
            SFSpeechRecognizer.requestAuthorization { continuation.resume(returning: $0) }
        }
        return speechAuthorization(for: requested)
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
