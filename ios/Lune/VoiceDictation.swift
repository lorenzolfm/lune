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

struct DictationSensoryCue: Equatable {
    enum Kind: Equatable {
        case listening, stopped, error
    }

    private(set) var count: UInt64 = 0
    private(set) var kind: Kind?

    init() {}

    mutating func fire(_ kind: Kind) {
        count &+= 1
        self.kind = kind
    }
}

private struct DictationAnnouncements {
    let bus: AnnouncementBus
    let surface: UUID?

    func post(_ spoken: Spoken) {
        bus.post(spoken, on: surface)
    }
}

@Observable
final class VoiceDictation {
    private enum Phase {
        case idle(notice: DictationNotice?)
        case starting(
            id: UInt64,
            task: Task<Void, Never>,
            early: [VoiceEvent],
            announcements: DictationAnnouncements
        )
        case listening(
            id: UInt64,
            baseText: String,
            announcements: DictationAnnouncements
        )
        case finishing(
            id: UInt64,
            baseText: String,
            timeout: Task<Void, Never>,
            announcements: DictationAnnouncements
        )
    }

    private let capture: AudioCapture
    private let requestSpeech: @Sendable () async -> DictationNotice?
    private let requestMicrophone: @Sendable () async -> Bool
    private var phase: Phase = .idle(notice: nil)
    private var nextSessionID: UInt64 = 0
    private(set) var sensoryCue = DictationSensoryCue()

    init(
        capture: AudioCapture = AudioCapture(),
        requestSpeech: @escaping @Sendable () async -> DictationNotice? =
            VoiceDictation.ensureSpeechAuthorization,
        requestMicrophone: @escaping @Sendable () async -> Bool =
            VoiceDictation.ensureMicrophonePermission
    ) {
        self.capture = capture
        self.requestSpeech = requestSpeech
        self.requestMicrophone = requestMicrophone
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
        announcements: AnnouncementBus,
        surface: UUID? = nil
    ) {
        let target = DictationAnnouncements(bus: announcements, surface: surface)
        switch phase {
        case .idle:
            start(into: outbox, announcements: target)
        case .starting, .finishing:
            stop()
        case .listening(let sessionID, let baseText, _):
            beginFinish(sessionID: sessionID, baseText: baseText, announcements: target)
        }
    }

    func finish() {
        switch phase {
        case .idle:
            return
        case .starting, .finishing:
            stop()
        case .listening(let sessionID, let baseText, let announcements):
            beginFinish(sessionID: sessionID, baseText: baseText, announcements: announcements)
        }
    }

    func stop() { endCapture(notice: nil) }

    func clearNotice() {
        if case .idle = phase { phase = .idle(notice: nil) }
    }

    private func isStarting(_ sessionID: UInt64) -> Bool {
        if case .starting(let activeID, _, _, _) = phase, activeID == sessionID {
            true
        } else {
            false
        }
    }

    private func start(into outbox: Outbox, announcements: DictationAnnouncements) {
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
                self.failStart(speechNotice, announcements: announcements)
                return
            }
            let micAllowed = await micCheck()
            guard !Task.isCancelled, self.isStarting(sessionID) else { return }
            guard micAllowed else {
                let message =
                    "Microphone access is turned off. Enable it in Settings or type your reply."
                self.failStart(
                    DictationNotice(message: message, opensSettings: true),
                    announcements: announcements
                )
                return
            }
            await self.beginCapture(sessionID: sessionID, into: outbox)
        }
        phase = .starting(id: sessionID, task: task, early: [], announcements: announcements)
    }

    private func failStart(
        _ notice: DictationNotice,
        announcements: DictationAnnouncements
    ) {
        precondition(isActive)
        phase = .idle(notice: notice)
        assert(!isActive)
        sensoryCue.fire(.error)
        announcements.post(Spoken(notice.message))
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
            guard !Task.isCancelled,
                case .starting(sessionID, _, let early, let announcements) = phase
            else {
                capture.cancel(sessionID: sessionID)
                return
            }
            guard !outbox.locked else {
                endCapture(notice: nil)
                return
            }
            phase = .listening(id: sessionID, baseText: outbox.typed, announcements: announcements)
            precondition(isListening)
            sensoryCue.fire(.listening)
            announcements.post(Spoken("Dictation listening"))
            for event in early { handle(event, sessionID: sessionID, into: outbox) }
        } catch {
            capture.cancel(sessionID: sessionID)
            guard !Task.isCancelled,
                case .starting(sessionID, _, _, let announcements) = phase
            else { return }
            let message =
                (error as? VoiceStartError)?.message
                ?? "Dictation couldn't start (\(error.localizedDescription)). You can still type your reply."
            failStart(DictationNotice(message: message), announcements: announcements)
        }
    }

    private func beginFinish(
        sessionID: UInt64,
        baseText: String,
        announcements: DictationAnnouncements
    ) {
        precondition(isListening)
        let timeout = Task { [weak self, capture] in
            await capture.finish(sessionID: sessionID)
            try? await Task.sleep(for: .milliseconds(600))
            guard !Task.isCancelled, let self else { return }
            if case .finishing(let activeID, _, _, _) = self.phase, activeID == sessionID {
                self.endCapture(notice: nil)
            }
        }
        phase = .finishing(
            id: sessionID, baseText: baseText, timeout: timeout, announcements: announcements)
    }

    private func activeSession(_ sessionID: UInt64) -> (String, Bool)? {
        switch phase {
        case .listening(let id, let base, _) where id == sessionID: (base, false)
        case .finishing(let id, let base, _, _) where id == sessionID: (base, true)
        default: nil
        }
    }

    private func handle(_ event: VoiceEvent, sessionID: UInt64, into outbox: Outbox) {
        if case .starting(sessionID, let task, let early, let announcements) = phase {
            phase = .starting(
                id: sessionID, task: task, early: early + [event], announcements: announcements)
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
        let announcements: DictationAnnouncements
        switch phase {
        case .idle: return
        case .starting(let id, let task, _, let active):
            task.cancel()
            capture.cancel(sessionID: id)
            announcements = active
        case .listening(let id, _, let active):
            capture.cancel(sessionID: id)
            announcements = active
        case .finishing(let id, _, let timeout, let active):
            timeout.cancel()
            capture.cancel(sessionID: id)
            announcements = active
        }
        phase = .idle(notice: notice)
        assert(!isActive)
        sensoryCue.fire(notice == nil ? .stopped : .error)
        announcements.post(Spoken(notice?.message ?? "Dictation stopped"))
    }
}

extension VoiceDictation {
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
