import AVFAudio
import Dispatch
import Foundation
import Speech

nonisolated enum VoiceEvent: Sendable {
    case transcript(String, isFinal: Bool)
    case interrupted(String)
    case failed(String)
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

nonisolated struct CaptureHandle: Sendable {
    let finish: @Sendable () -> Void
    let cancel: @Sendable () -> Void
    let cancelFinishing: @Sendable () -> Void

    init(
        finish: @escaping @Sendable () -> Void = {},
        cancel: @escaping @Sendable () -> Void,
        cancelFinishing: (@Sendable () -> Void)? = nil
    ) {
        self.finish = finish
        self.cancel = cancel
        self.cancelFinishing = cancelFinishing ?? cancel
    }
}

nonisolated private struct RunningCapture: @unchecked Sendable {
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

nonisolated final class AudioCapture: @unchecked Sendable {
    typealias EventHandler = @Sendable @MainActor (VoiceEvent) -> Void
    typealias StartSession = @Sendable (@escaping EventHandler) throws -> CaptureHandle

    private enum Stage {
        case stopped
        case recording(sessionID: UInt64, handle: CaptureHandle)
        case finishing(sessionID: UInt64, handle: CaptureHandle)
    }

    private static let sharedQueue = DispatchQueue(
        label: "com.lorenzolfm.lune.voice-dictation", qos: .userInitiated)

    private let queue: DispatchQueue
    private let startSession: StartSession
    private var stage: Stage = .stopped

    private var activeID: UInt64? {
        switch stage {
        case .stopped: nil
        case .recording(let sessionID, _), .finishing(let sessionID, _): sessionID
        }
    }

    init(
        queue: DispatchQueue = AudioCapture.sharedQueue,
        startSession: @escaping StartSession = AudioCapture.liveStart
    ) {
        self.queue = queue
        self.startSession = startSession
    }

    deinit {
        switch stage {
        case .stopped: return
        case .recording(_, let handle):
            stage = .stopped
            queue.async { handle.cancel() }
        case .finishing(_, let handle):
            stage = .stopped
            queue.async { handle.cancelFinishing() }
        }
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

    func finish(sessionID: UInt64) async {
        await withCheckedContinuation { continuation in
            queue.async {
                self.finishOnQueue(sessionID: sessionID)
                continuation.resume()
            }
        }
    }

    func cancel(sessionID: UInt64) {
        queue.async {
            guard self.activeID == sessionID else { return }
            self.tearDownOnQueue()
        }
    }

    private func startOnQueue(sessionID: UInt64, onEvent: @escaping EventHandler) throws {
        tearDownOnQueue()
        let handle = try startSession(onEvent)
        stage = .recording(sessionID: sessionID, handle: handle)
    }

    private func finishOnQueue(sessionID: UInt64) {
        guard case .recording(sessionID, let handle) = stage else { return }
        stage = .finishing(sessionID: sessionID, handle: handle)
        handle.finish()
    }

    private func tearDownOnQueue() {
        let ending = stage
        stage = .stopped
        switch ending {
        case .stopped: return
        case .recording(_, let handle): handle.cancel()
        case .finishing(_, let handle): handle.cancelFinishing()
        }
    }

    private static func liveStart(onEvent: @escaping EventHandler) throws -> CaptureHandle {
        let recognizer = try makeRecognizer()
        let session = AVAudioSession.sharedInstance()
        try configure(session)
        try session.setActive(true, options: .notifyOthersOnDeactivation)
        do {
            let active = try startCapture(recognizer: recognizer, onEvent: onEvent)
            return CaptureHandle(
                finish: { active.finish() },
                cancel: { active.cancel() },
                cancelFinishing: { active.cancelFinishing() }
            )
        } catch {
            RunningCapture.deactivateSession()
            throw error
        }
    }

    static func configure(_ session: AVAudioSession) throws {
        try session.setCategory(.record, mode: .measurement, options: .duckOthers)
        try? session.setAllowHapticsAndSystemSoundsDuringRecording(true)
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

    private static func makeRecognizer() throws -> SFSpeechRecognizer {
        guard let recognizer = SFSpeechRecognizer(locale: .current), recognizer.isAvailable else {
            throw VoiceStartError.unavailable
        }
        guard recognizer.supportsOnDeviceRecognition else {
            throw VoiceStartError.onDeviceUnavailable
        }
        return recognizer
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
