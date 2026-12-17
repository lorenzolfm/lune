import AVFAudio
import Foundation
import Observation
import Speech

nonisolated private enum VoiceEvent: Sendable {
    case transcript(String, isFinal: Bool)
    case failed(String)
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

nonisolated private final class AudioCapture {
    private var engine: AVAudioEngine?
    private var request: SFSpeechAudioBufferRecognitionRequest?
    private var task: SFSpeechRecognitionTask?
    private var active = false

    deinit {
        stop()
    }

    func start(
        onEvent: @escaping @Sendable @MainActor (VoiceEvent) -> Void
    ) throws {
        stop()
        let recognizer = try makeRecognizer()
        try activateSession()
        let (engine, request) = try startEngine()
        self.engine = engine
        self.request = request
        task = recognizer.recognitionTask(with: request) { result, error in
            if let result {
                let text = result.bestTranscription.formattedString
                let isFinal = result.isFinal
                Task { @MainActor in
                    onEvent(.transcript(text, isFinal: isFinal))
                }
            }
            if let error {
                let message = error.localizedDescription
                Task { @MainActor in
                    onEvent(.failed(message))
                }
            }
        }
    }

    func stop() {
        engine?.stop()
        engine?.inputNode.removeTap(onBus: 0)
        request?.endAudio()
        task?.cancel()
        engine = nil
        request = nil
        task = nil
        if active {
            active = false
            try? AVAudioSession.sharedInstance().setActive(
                false, options: .notifyOthersOnDeactivation)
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
        active = true
    }

    private func startEngine() throws -> (AVAudioEngine, SFSpeechAudioBufferRecognitionRequest) {
        let engine = AVAudioEngine()
        let inputNode = engine.inputNode
        let format = inputNode.outputFormat(forBus: 0)
        guard format.sampleRate > 0, format.channelCount > 0 else {
            stop()
            throw VoiceStartError.invalidAudioFormat
        }
        let request = SFSpeechAudioBufferRecognitionRequest()
        request.shouldReportPartialResults = true
        request.requiresOnDeviceRecognition = true
        inputNode.removeTap(onBus: 0)
        inputNode.installTap(onBus: 0, bufferSize: 1024, format: format) { buffer, _ in
            request.append(buffer)
        }
        engine.prepare()
        do {
            try engine.start()
        } catch {
            inputNode.removeTap(onBus: 0)
            stop()
            throw error
        }
        return (engine, request)
    }
}

@Observable
final class VoiceDictation {
    private(set) var isListening = false
    private(set) var notice: String?
    private var capture: AudioCapture?
    private var sessionID: UInt64 = 0
    private var baseText = ""

    func toggle(into outbox: Outbox) {
        if isListening {
            stop()
            return
        }
        start(into: outbox)
    }

    func stop() {
        sessionID += 1
        isListening = false
        capture?.stop()
        capture = nil
    }

    func clearNotice() {
        notice = nil
    }

    private func start(into outbox: Outbox) {
        sessionID += 1
        let requestID = sessionID
        notice = nil
        baseText = outbox.typed
        Task {
            let speechStatus = await Self.ensureSpeechAuthorization()
            guard requestID == sessionID else { return }
            guard speechStatus == .authorized else {
                notice = Self.speechDeniedMessage(for: speechStatus)
                return
            }
            let micAllowed = await Self.ensureMicrophonePermission()
            guard requestID == sessionID else { return }
            guard micAllowed else {
                notice =
                    "Microphone access is turned off. Enable it in Settings or type your reply."
                return
            }
            beginCapture(requestID: requestID, into: outbox)
        }
    }

    private func beginCapture(requestID: UInt64, into outbox: Outbox) {
        let capture = AudioCapture()
        do {
            try capture.start { [weak self] event in
                guard let self, self.sessionID == requestID else { return }
                self.handle(event, into: outbox)
            }
            self.capture = capture
            isListening = true
        } catch let error as VoiceStartError {
            capture.stop()
            notice = error.message
        } catch {
            capture.stop()
            let detail = error.localizedDescription
            notice = "Dictation couldn't start (\(detail)). You can still type your reply."
        }
    }

    private func handle(_ event: VoiceEvent, into outbox: Outbox) {
        switch event {
        case .transcript(let spoken, let isFinal):
            outbox.typed = Self.merged(base: baseText, spoken: spoken)
            if isFinal {
                stop()
            }
        case .failed(let message):
            stop()
            notice = "Dictation stopped: \(message)"
        }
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

    private static func speechDeniedMessage(for status: SFSpeechRecognizerAuthorizationStatus)
        -> String
    {
        switch status {
        case .restricted:
            "Speech recognition is restricted on this device. You can still type your reply."
        case .denied, .notDetermined, .authorized:
            "Speech recognition is turned off. Enable it in Settings or type your reply."
        @unknown default:
            "Speech recognition isn't available right now. You can still type your reply."
        }
    }

    nonisolated private static func ensureSpeechAuthorization() async
        -> SFSpeechRecognizerAuthorizationStatus
    {
        let current = SFSpeechRecognizer.authorizationStatus()
        guard current == .notDetermined else { return current }
        return await withCheckedContinuation { continuation in
            SFSpeechRecognizer.requestAuthorization { status in
                continuation.resume(returning: status)
            }
        }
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
