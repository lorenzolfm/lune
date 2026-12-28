import Foundation
import LunePhone
import Observation
import SwiftUI
import UIKit
import VisionKit

struct PairingLink: Equatable, Sendable {
    let host: String
    let token: String

    init?(url: URL) {
        guard let components = URLComponents(url: url, resolvingAgainstBaseURL: false),
            components.scheme?.lowercased() == "lune",
            components.host?.lowercased() == "pair",
            let items = components.queryItems
        else { return nil }
        let rawHost = items.first { $0.name == "host" }?.value?
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let rawToken = items.first { $0.name == "token" }?.value?
            .trimmingCharacters(in: .whitespacesAndNewlines)
        guard let host = rawHost, !host.isEmpty,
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
            if luned.hosts.contains(canonical) {
                luned.refresh(via: canonical)
                resolved = canonical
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

    var body: some View {
        NavigationStack {
            Group {
                if DataScannerViewController.isSupported && DataScannerViewController.isAvailable {
                    QRDataScannerView { payload in
                        dismiss()
                        onScan(payload)
                    }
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

    func makeCoordinator() -> Coordinator {
        Coordinator(onCode: onCode)
    }

    func makeUIViewController(context: Context) -> DataScannerViewController {
        let controller = DataScannerViewController(
            recognizedDataTypes: [.barcode(symbologies: [.qr])],
            qualityLevel: .balanced,
            recognizesMultipleItems: false,
            isHighFrameRateTrackingEnabled: false,
            isPinchToZoomEnabled: true,
            isGuidanceEnabled: true,
            isHighlightingEnabled: true
        )
        controller.delegate = context.coordinator
        try? controller.startScanning()
        return controller
    }

    func updateUIViewController(_ uiViewController: DataScannerViewController, context: Context) {}

    static func dismantleUIViewController(
        _ uiViewController: DataScannerViewController,
        coordinator: Coordinator
    ) {
        uiViewController.stopScanning()
    }

    final class Coordinator: NSObject, DataScannerViewControllerDelegate {
        private let onCode: (String) -> Void
        private var handled = false

        init(onCode: @escaping (String) -> Void) {
            self.onCode = onCode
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
}
