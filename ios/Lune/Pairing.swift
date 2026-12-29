import Foundation
import LunePhone
import Observation
import SwiftUI
import UIKit
import Vision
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
        guard !isPairing else {
            return .failure(PairingFailure(message: "Pairing is already in progress."))
        }
        isPairing = true
        defer { isPairing = false }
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

struct QRScannerUnavailable: Equatable, Sendable {
    let message: String
    let canOpenSettings: Bool

    static let unsupported = QRScannerUnavailable(
        message:
            "This device does not support QR scanning. Enter your machine's Tailscale name manually.",
        canOpenSettings: false
    )

    static let cameraRestricted = QRScannerUnavailable(
        message:
            "Allow camera access in Settings or enter your machine's Tailscale name manually.",
        canOpenSettings: true
    )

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
        let message = description.isEmpty ? Self.cameraRestricted.message : description
        return QRScannerUnavailable(message: message, canOpenSettings: true)
    }
}

enum QRScanOutcome: Equatable, Sendable {
    case accepted(PairingLink)
    case invalid(String)
    case ignored
}

struct QRScannerState: Equatable, Sendable {
    static let invalidLinkMessage = "That QR code is not a valid Lune pairing link."

    private(set) var hasAccepted = false
    private(set) var unavailable: QRScannerUnavailable?
    private(set) var invalidNotice: String?
    private var lastInvalidPayload: String?

    mutating func receive(payload: String) -> QRScanOutcome {
        guard !hasAccepted, unavailable == nil else { return .ignored }
        if let link = PairingLink(code: payload) {
            hasAccepted = true
            invalidNotice = nil
            lastInvalidPayload = nil
            return .accepted(link)
        }
        let normalized = payload.trimmingCharacters(in: .whitespacesAndNewlines)
        guard normalized != lastInvalidPayload else { return .ignored }
        lastInvalidPayload = normalized
        invalidNotice = Self.invalidLinkMessage
        return .invalid(Self.invalidLinkMessage)
    }

    mutating func dismissInvalidNotice() { invalidNotice = nil }

    mutating func markUnavailable(_ reason: QRScannerUnavailable) {
        unavailable = reason
        invalidNotice = nil
    }
}

struct QRScannerSheet: View {
    let onScan: (PairingLink) -> Void
    @Environment(\.dismiss) private var dismiss
    @Environment(\.openURL) private var openURL
    @Environment(SensoryBus.self) private var sensory
    @Environment(AnnouncementBus.self) private var announcements
    @State private var unavailable: QRScannerUnavailable?
    @State private var invalidNotice: String?

    private var activeUnavailable: QRScannerUnavailable? {
        unavailable
            ?? QRScannerUnavailable.initial(
                isSupported: DataScannerViewController.isSupported,
                isAvailable: DataScannerViewController.isAvailable
            )
    }

    var body: some View {
        NavigationStack {
            Group {
                if let activeUnavailable {
                    unavailableView(activeUnavailable)
                } else {
                    QRDataScannerView(
                        onLink: { link in
                            invalidNotice = nil
                            dismiss()
                            onScan(link)
                        },
                        onInvalidCode: { message in
                            invalidNotice = message
                            announcements.post(Spoken.error(message))
                            sensory.fire(.error)
                        },
                        onUnavailable: { reason in
                            invalidNotice = nil
                            unavailable = reason
                        }
                    )
                    .ignoresSafeArea()
                    .safeAreaInset(edge: .top, spacing: 0) {
                        if let invalidNotice {
                            ErrorBanner(invalidNotice) { self.invalidNotice = nil }
                        }
                    }
                }
            }
            .navigationTitle("Scan QR code")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
            }
        }
    }

    private func unavailableView(_ reason: QRScannerUnavailable) -> some View {
        ContentUnavailableView {
            Label("Camera unavailable", systemImage: "qrcode.viewfinder")
        } description: {
            Text(reason.message)
        } actions: {
            if reason.canOpenSettings,
                let settingsURL = URL(string: UIApplication.openSettingsURLString)
            {
                Button("Open Settings") { openURL(settingsURL) }
                    .prominentAction()
                    .touchTarget()
            }
            Button("Enter manually") { dismiss() }
                .touchTarget()
        }
        .moonlit()
    }
}

private struct QRDataScannerView: UIViewControllerRepresentable {
    let onLink: (PairingLink) -> Void
    let onInvalidCode: (String) -> Void
    let onUnavailable: (QRScannerUnavailable) -> Void

    func makeUIViewController(context: Context) -> QRScannerHostController {
        QRScannerHostController(
            onLink: onLink, onInvalidCode: onInvalidCode, onUnavailable: onUnavailable)
    }

    func updateUIViewController(_ uiViewController: QRScannerHostController, context: Context) {}

    static func dismantleUIViewController(
        _ uiViewController: QRScannerHostController, coordinator: ()
    ) {
        uiViewController.stop()
    }
}

private final class QRScannerHostController: UIViewController, DataScannerViewControllerDelegate {
    private let onLink: (PairingLink) -> Void
    private let onInvalidCode: (String) -> Void
    private let onUnavailable: (QRScannerUnavailable) -> Void
    private let scanner: DataScannerViewController
    private var state = QRScannerState()

    init(
        onLink: @escaping (PairingLink) -> Void,
        onInvalidCode: @escaping (String) -> Void,
        onUnavailable: @escaping (QRScannerUnavailable) -> Void
    ) {
        self.onLink = onLink
        self.onInvalidCode = onInvalidCode
        self.onUnavailable = onUnavailable
        self.scanner = DataScannerViewController(
            recognizedDataTypes: [.barcode(symbologies: [.qr])],
            qualityLevel: .balanced,
            recognizesMultipleItems: false,
            isHighFrameRateTrackingEnabled: false,
            isPinchToZoomEnabled: true,
            isGuidanceEnabled: true,
            isHighlightingEnabled: true
        )
        super.init(nibName: nil, bundle: nil)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

    override func viewDidLoad() {
        super.viewDidLoad()
        scanner.delegate = self
        addChild(scanner)
        scanner.view.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(scanner.view)
        NSLayoutConstraint.activate([
            scanner.view.topAnchor.constraint(equalTo: view.topAnchor),
            scanner.view.bottomAnchor.constraint(equalTo: view.bottomAnchor),
            scanner.view.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            scanner.view.trailingAnchor.constraint(equalTo: view.trailingAnchor),
        ])
        scanner.didMove(toParent: self)
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        guard !state.hasAccepted, state.unavailable == nil, !scanner.isScanning else { return }
        do {
            try scanner.startScanning()
        } catch {
            reportUnavailable(QRScannerUnavailable.from(startError: error))
        }
    }

    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        stop()
    }

    func stop() {
        if scanner.isScanning { scanner.stopScanning() }
    }

    func dataScanner(
        _ dataScanner: DataScannerViewController,
        didAdd addedItems: [RecognizedItem],
        allItems: [RecognizedItem]
    ) { handle(addedItems, from: dataScanner) }

    func dataScanner(_ dataScanner: DataScannerViewController, didTapOn item: RecognizedItem) {
        handle([item], from: dataScanner)
    }

    func dataScanner(
        _ dataScanner: DataScannerViewController,
        becameUnavailableWithError error: DataScannerViewController.ScanningUnavailable
    ) { reportUnavailable(QRScannerUnavailable.from(error)) }

    private func reportUnavailable(_ reason: QRScannerUnavailable) {
        stop()
        state.markUnavailable(reason)
        onUnavailable(reason)
    }

    private func handle(_ items: [RecognizedItem], from scanner: DataScannerViewController) {
        guard !state.hasAccepted else { return }
        for item in items {
            if case .barcode(let barcode) = item,
                let payload = barcode.payloadStringValue
            {
                switch state.receive(payload: payload) {
                case .accepted(let link):
                    scanner.stopScanning()
                    onLink(link)
                    return
                case .invalid(let message):
                    onInvalidCode(message)
                case .ignored:
                    break
                }
            }
        }
    }
}
