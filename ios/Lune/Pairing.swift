import Foundation
import LunePhone
import Observation
import SwiftUI
import VisionKit

struct PairingLink: Equatable, Sendable {
    let host: String
    let token: String

    static func isPairingURL(_ url: URL) -> Bool {
        guard let components = URLComponents(url: url, resolvingAgainstBaseURL: false) else {
            return false
        }
        return components.scheme?.lowercased() == "lune"
            && components.host?.lowercased() == "pair"
    }

    init?(url: URL) {
        guard let components = URLComponents(url: url, resolvingAgainstBaseURL: false),
            components.scheme?.lowercased() == "lune",
            components.host?.lowercased() == "pair",
            components.path.isEmpty || components.path == "/",
            let items = components.queryItems
        else { return nil }
        let rawHost = items.first { $0.name == "host" }?.value?
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let rawToken = items.first { $0.name == "token" }?.value?
            .trimmingCharacters(in: .whitespacesAndNewlines)
        guard let host = rawHost, !host.isEmpty,
            !host.contains(where: \.isWhitespace),
            let token = rawToken, !token.isEmpty,
            !token.contains(where: \.isWhitespace)
        else { return nil }
        self.host = host
        self.token = token
    }

    init?(code: String) {
        let trimmed = code.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let url = URL(string: trimmed) else { return nil }
        self.init(url: url)
    }
}

@Observable
@MainActor
final class PairingCoordinator {
    typealias ClaimHandler = @Sendable (String, String) async throws -> String

    private(set) var isPairing = false
    var alertMessage: String?
    private let claim: ClaimHandler

    init(
        claim: @escaping ClaimHandler = { host, token in
            try await LunePhone.pair(host: host, token: token)
        }
    ) {
        self.claim = claim
    }

    @discardableResult
    func pair(
        _ link: PairingLink,
        luned: Luned,
        sensory: SensoryBus,
        announcements: AnnouncementBus,
        presentAlertOnError: Bool = false
    ) async -> Result<String, PairingFailure> {
        assert(!link.host.isEmpty)
        assert(!link.token.isEmpty)
        guard !isPairing else {
            return .failure(PairingFailure(message: "Pairing is already in progress."))
        }
        isPairing = true
        let pending = announcements.post(
            Spoken.pairingMachine, settles: AnnouncementBus.busySettle)
        assert(announcements.isPending(pending))
        defer {
            assert(isPairing)
            announcements.cancel(pending)
            assert(!announcements.isPending(pending))
            isPairing = false
        }
        do {
            let canonical = try await claim(link.host, link.token)
            let resolved: String
            if let existing = matchedHost(named: canonical, watched: luned.hosts) {
                luned.refresh(via: existing)
                resolved = existing
            } else {
                resolved = try luned.add(canonical)
            }
            announcements.post(Spoken.pairedMachine(resolved))
            sensory.fire(.success)
            return .success(resolved)
        } catch {
            let why = reason(error)
            if presentAlertOnError {
                alertMessage = why
            }
            announcements.post(Spoken.error(why))
            sensory.fire(.error)
            return .failure(PairingFailure(message: why))
        }
    }
}

struct PairingFailure: Error, Equatable {
    let message: String
}

extension Spoken {
    static let pairingMachine = Spoken("Pairing…", .low)

    static func cameraUnavailable(_ reason: QRScannerUnavailable) -> Spoken {
        assert(!reason.message.isEmpty)
        assert(reason.message == reason.message.trimmingCharacters(in: .whitespacesAndNewlines))
        return Spoken.error("Camera unavailable: \(reason.message)")
    }
}

struct QRScannerUnavailable: Equatable, Sendable {
    private enum Kind: Equatable, Sendable {
        case unsupported
        case cameraRestricted
        case startFailed(String)
    }

    private let kind: Kind

    private init(kind: Kind) {
        if case .startFailed(let message) = kind {
            assert(!message.isEmpty)
            assert(message == message.trimmingCharacters(in: .whitespacesAndNewlines))
        }
        self.kind = kind
    }

    var message: String {
        switch kind {
        case .unsupported:
            "This device does not support QR scanning. Enter your machine's Tailscale name manually."
        case .cameraRestricted:
            "Allow camera access in Settings or enter your machine's Tailscale name manually."
        case .startFailed(let message):
            message
        }
    }

    var canOpenSettings: Bool {
        switch kind {
        case .unsupported: false
        case .cameraRestricted, .startFailed: true
        }
    }

    static let unsupported = QRScannerUnavailable(kind: .unsupported)
    static let cameraRestricted = QRScannerUnavailable(kind: .cameraRestricted)

    static func initial(isSupported: Bool, isAvailable: Bool) -> QRScannerUnavailable? {
        guard isSupported else { return .unsupported }
        guard isAvailable else { return .cameraRestricted }
        return nil
    }

    static func from(_ reason: DataScannerViewController.ScanningUnavailable)
        -> QRScannerUnavailable
    {
        switch reason {
        case .unsupported: .unsupported
        case .cameraRestricted: .cameraRestricted
        @unknown default: .cameraRestricted
        }
    }

    static func from(startError error: any Error) -> QRScannerUnavailable {
        if let unavailable = error as? DataScannerViewController.ScanningUnavailable {
            return from(unavailable)
        }
        let description = error.localizedDescription.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !description.isEmpty else { return .cameraRestricted }
        let mapped = QRScannerUnavailable(kind: .startFailed(description))
        assert(!mapped.message.isEmpty)
        return mapped
    }
}

enum QRScanOutcome: Equatable, Sendable {
    case accepted(PairingLink)
    case invalid(String)
    case ignored
}

struct QRScannerState: Equatable, Sendable {
    static let invalidLinkMessage = "That QR code is not a valid Lune pairing link."
    static let batchPayloadsMax = 32

    private enum Phase: Equatable, Sendable {
        case ready
        case invalid(lastPayload: String, showingNotice: Bool)
        case accepted(PairingLink)
        case unavailable(QRScannerUnavailable)
    }

    private var phase: Phase

    init(initialUnavailable: QRScannerUnavailable? = nil) {
        if let initialUnavailable {
            self.phase = .unavailable(initialUnavailable)
        } else {
            self.phase = .ready
        }
    }

    var hasAccepted: Bool {
        if case .accepted = phase { true } else { false }
    }

    var unavailable: QRScannerUnavailable? {
        if case .unavailable(let reason) = phase { reason } else { nil }
    }

    var invalidNotice: String? {
        if case .invalid(_, showingNotice: true) = phase { Self.invalidLinkMessage } else { nil }
    }

    var isScanning: Bool {
        switch phase {
        case .ready, .invalid: true
        case .accepted, .unavailable: false
        }
    }

    mutating func receive(payload: String) -> QRScanOutcome {
        guard isScanning else { return .ignored }
        if let link = PairingLink(code: payload) {
            phase = .accepted(link)
            assert(hasAccepted)
            assert(unavailable == nil)
            assert(invalidNotice == nil)
            return .accepted(link)
        }
        let normalized = payload.trimmingCharacters(in: .whitespacesAndNewlines)
        if case .invalid(let lastPayload, _) = phase, normalized == lastPayload {
            return .ignored
        }
        phase = .invalid(lastPayload: normalized, showingNotice: true)
        assert(invalidNotice == Self.invalidLinkMessage)
        assert(!hasAccepted)
        return .invalid(Self.invalidLinkMessage)
    }

    mutating func receive(payloads: [String]) -> QRScanOutcome {
        assert(Self.batchPayloadsMax > 0)
        guard isScanning else { return .ignored }
        let bounded = payloads.prefix(Self.batchPayloadsMax)
        for payload in bounded {
            if let link = PairingLink(code: payload) {
                phase = .accepted(link)
                assert(hasAccepted)
                assert(invalidNotice == nil)
                return .accepted(link)
            }
        }
        for payload in bounded {
            let outcome = receive(payload: payload)
            switch outcome {
            case .invalid:
                assert(invalidNotice == Self.invalidLinkMessage)
                return outcome
            case .ignored:
                continue
            case .accepted:
                assertionFailure("valid pairing link should have been accepted in the first pass")
                return outcome
            }
        }
        return .ignored
    }

    mutating func dismissInvalidNotice() {
        if case .invalid(let lastPayload, showingNotice: true) = phase {
            phase = .invalid(lastPayload: lastPayload, showingNotice: false)
        }
        assert(invalidNotice == nil)
    }

    @discardableResult
    mutating func markUnavailable(_ reason: QRScannerUnavailable) -> Bool {
        switch phase {
        case .accepted:
            return false
        case .unavailable(let existing) where existing == reason:
            return false
        case .ready, .invalid, .unavailable:
            phase = .unavailable(reason)
            assert(unavailable == reason)
            assert(invalidNotice == nil)
            assert(!hasAccepted)
            return true
        }
    }

    mutating func refreshAvailability(isSupported: Bool, isAvailable: Bool) {
        if case .accepted = phase { return }
        if let reason = QRScannerUnavailable.initial(
            isSupported: isSupported, isAvailable: isAvailable)
        {
            markUnavailable(reason)
            assert(unavailable == reason)
            assert(invalidNotice == nil)
        } else if case .unavailable = phase {
            phase = .ready
            assert(isScanning)
            assert(unavailable == nil)
        }
    }
}
