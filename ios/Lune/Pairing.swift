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

struct QRScannerSheet: View {
    let onScan: (String) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var failure: String?

    var body: some View {
        NavigationStack {
            Group {
                if let failure {
                    ContentUnavailableView(
                        "Camera unavailable",
                        systemImage: "qrcode.viewfinder",
                        description: Text(failure)
                    )
                } else if DataScannerViewController.isSupported
                    && DataScannerViewController.isAvailable
                {
                    QRDataScannerView(
                        onCode: { payload in
                            dismiss()
                            onScan(payload)
                        },
                        onFailure: { message in
                            failure = message
                        }
                    )
                    .ignoresSafeArea()
                } else {
                    ContentUnavailableView(
                        "Camera unavailable",
                        systemImage: "qrcode.viewfinder",
                        description: Text(
                            "Allow camera access in Settings or enter your machine's Tailscale name manually."
                        )
                    )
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
}

private struct QRDataScannerView: UIViewControllerRepresentable {
    let onCode: (String) -> Void
    let onFailure: (String) -> Void

    func makeUIViewController(context: Context) -> QRScannerHostController {
        QRScannerHostController(onCode: onCode, onFailure: onFailure)
    }

    func updateUIViewController(_ uiViewController: QRScannerHostController, context: Context) {}

    static func dismantleUIViewController(
        _ uiViewController: QRScannerHostController,
        coordinator: ()
    ) {
        uiViewController.stop()
    }
}

private final class QRScannerHostController: UIViewController, DataScannerViewControllerDelegate {
    private let onCode: (String) -> Void
    private let onFailure: (String) -> Void
    private let scanner: DataScannerViewController
    private var handled = false

    init(onCode: @escaping (String) -> Void, onFailure: @escaping (String) -> Void) {
        self.onCode = onCode
        self.onFailure = onFailure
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
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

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
        guard !handled, !scanner.isScanning else { return }
        do {
            try scanner.startScanning()
        } catch {
            onFailure(error.localizedDescription)
        }
    }

    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        stop()
    }

    func stop() {
        if scanner.isScanning {
            scanner.stopScanning()
        }
    }

    func dataScanner(
        _ dataScanner: DataScannerViewController,
        didAdd addedItems: [RecognizedItem],
        allItems: [RecognizedItem]
    ) {
        handle(addedItems, from: dataScanner)
    }

    func dataScanner(
        _ dataScanner: DataScannerViewController,
        didTapOn item: RecognizedItem
    ) {
        handle([item], from: dataScanner)
    }

    private func handle(
        _ items: [RecognizedItem],
        from scanner: DataScannerViewController
    ) {
        guard !handled else { return }
        for item in items {
            if case .barcode(let barcode) = item,
                let payload = barcode.payloadStringValue
            {
                handled = true
                scanner.stopScanning()
                onCode(payload)
                return
            }
        }
    }
}
