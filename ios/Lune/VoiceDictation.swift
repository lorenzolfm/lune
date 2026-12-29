import AVFAudio
import Foundation
import Observation
import Speech

nonisolated enum DictationState: Equatable, Sendable {
    case idle, starting, listening, finishing
}

nonisolated struct DictationNotice: Equatable, Sendable {
    let message: String
    var opensSettings = false
}

@Observable
final class VoiceDictation {
    private enum Phase {
        case idle(notice: DictationNotice?)
        case starting(id: UInt64, task: Task<Void, Never>, early: [VoiceEvent])
        case listening(id: UInt64, baseText: String)
        case finishing(id: UInt64, baseText: String, timeout: Task<Void, Never>)
    }

    private let capture: AudioCapture
    private let requestSpeech: @Sendable () async -> DictationNotice?
    private let requestMicrophone: @Sendable () async -> Bool
    private var announcements: AnnouncementBus?
    private var surface: UUID?
    private var phase: Phase = .idle(notice: nil)
    private var nextSessionID: UInt64 = 0

    init(
        capture: AudioCapture = AudioCapture(),
        requestSpeech: @escaping @Sendable () async -> DictationNotice? =
            VoiceDictation.ensureSpeechAuthorization,
        requestMicrophone: @escaping @Sendable () async -> Bool =
            VoiceDictation.ensureMicrophonePermission,
        announcements: AnnouncementBus? = nil,
        surface: UUID? = nil
    ) {
        self.capture = capture
        self.requestSpeech = requestSpeech
        self.requestMicrophone = requestMicrophone
        self.announcements = announcements
        self.surface = surface
    }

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

    func toggle(
        into outbox: Outbox,
        announcements: AnnouncementBus? = nil,
        surface: UUID? = nil
    ) {
        if let announcements {
            self.announcements = announcements
            self.surface = surface
        }
        switch phase {
        case .idle: start(into: outbox)
        case .starting, .finishing: stop()
        case .listening(let sessionID, let baseText):
            beginFinish(sessionID: sessionID, baseText: baseText)
        }
    }

    func stop() { endCapture(notice: nil) }

    func clearNotice() {
        if case .idle = phase { phase = .idle(notice: nil) }
    }

    private func isStarting(_ sessionID: UInt64) -> Bool {
        if case .starting(let activeID, _, _) = phase, activeID == sessionID { true } else { false }
    }

    private func start(into outbox: Outbox) {
        precondition(!isActive)
        precondition(!outbox.locked)
        nextSessionID += 1
        let sessionID = nextSessionID
        let speechCheck = requestSpeech
        let micCheck = requestMicrophone
        let task = Task { [weak self] in
            let speechNotice = await speechCheck()
            guard !Task.isCancelled, let self, self.isStarting(sessionID) else { return }
            if let speechNotice {
                self.failStart(speechNotice)
                return
            }
            let micAllowed = await micCheck()
            guard !Task.isCancelled, self.isStarting(sessionID) else { return }
            guard micAllowed else {
                let message =
                    "Microphone access is turned off. Enable it in Settings or type your reply."
                self.failStart(DictationNotice(message: message, opensSettings: true))
                return
            }
            await self.beginCapture(sessionID: sessionID, into: outbox)
        }
        phase = .starting(id: sessionID, task: task, early: [])
    }

    private func failStart(_ notice: DictationNotice) {
        phase = .idle(notice: notice)
        announce(Spoken(notice.message))
    }

    private func beginCapture(sessionID: UInt64, into outbox: Outbox) async {
        guard !Task.isCancelled, isStarting(sessionID) else { return }
        guard !outbox.locked else {
            endCapture(notice: nil)
            return
        }
        do {
            try await capture.start(sessionID: sessionID) { [weak self] event in
                self?.handle(event, sessionID: sessionID, into: outbox)
            }
            guard !Task.isCancelled, case .starting(sessionID, _, let early) = phase else {
                capture.cancel(sessionID: sessionID)
                return
            }
            guard !outbox.locked else {
                endCapture(notice: nil)
                return
            }
            phase = .listening(id: sessionID, baseText: outbox.typed)
            precondition(isListening)
            announce(Spoken("Dictation listening"))
            for event in early { handle(event, sessionID: sessionID, into: outbox) }
        } catch {
            capture.cancel(sessionID: sessionID)
            guard !Task.isCancelled, isStarting(sessionID) else { return }
            let message =
                (error as? VoiceStartError)?.message
                ?? "Dictation couldn't start (\(error.localizedDescription)). You can still type your reply."
            failStart(DictationNotice(message: message))
        }
    }

    private func beginFinish(sessionID: UInt64, baseText: String) {
        let timeout = Task { [weak self, capture] in
            await capture.finish(sessionID: sessionID)
            try? await Task.sleep(for: .milliseconds(600))
            guard !Task.isCancelled, let self else { return }
            if case .finishing(let activeID, _, _) = self.phase, activeID == sessionID {
                self.endCapture(notice: nil)
            }
        }
        phase = .finishing(id: sessionID, baseText: baseText, timeout: timeout)
    }

    private func activeSession(_ sessionID: UInt64) -> (String, Bool)? {
        switch phase {
        case .listening(let id, let base) where id == sessionID: (base, false)
        case .finishing(let id, let base, _) where id == sessionID: (base, true)
        default: nil
        }
    }

    private func handle(_ event: VoiceEvent, sessionID: UInt64, into outbox: Outbox) {
        if case .starting(sessionID, let task, let early) = phase {
            phase = .starting(id: sessionID, task: task, early: early + [event])
            return
        }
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
        case .starting(let id, let task, _):
            task.cancel()
            capture.cancel(sessionID: id)
        case .listening(let id, _):
            capture.cancel(sessionID: id)
        case .finishing(let id, _, let timeout):
            timeout.cancel()
            capture.cancel(sessionID: id)
        }
        phase = .idle(notice: notice)
        announce(Spoken(notice?.message ?? "Dictation stopped"))
    }

    private func announce(_ spoken: Spoken) {
        announcements?.post(spoken, on: surface)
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
