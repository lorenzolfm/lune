import SwiftUI
import UIKit
import Vision
import VisionKit

struct QRScannerSheet: View {
    let onScan: (PairingLink) -> Void
    @Environment(\.dismiss) private var dismiss
    @Environment(\.openURL) private var openURL
    @Environment(\.scenePhase) private var scenePhase
    @Environment(SensoryBus.self) private var sensory
    @Environment(AnnouncementBus.self) private var announcements
    @State private var state = QRScannerState(
        initialUnavailable: QRScannerUnavailable.initial(
            isSupported: DataScannerViewController.isSupported,
            isAvailable: DataScannerViewController.isAvailable
        )
    )
    @State private var surface = UUID()

    var body: some View {
        NavigationStack {
            Group {
                if let unavailable = state.unavailable {
                    unavailableView(unavailable)
                } else {
                    QRDataScannerView(
                        onPayloads: handlePayloads,
                        onUnavailable: handleUnavailable
                    )
                    .ignoresSafeArea()
                    .safeAreaInset(edge: .top, spacing: 0) {
                        if let invalidNotice = state.invalidNotice {
                            ErrorBanner(invalidNotice) { state.dismissInvalidNotice() }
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
            .onChange(of: scenePhase) { oldPhase, newPhase in
                if oldPhase != .active, newPhase == .active {
                    state.refreshAvailability(
                        isSupported: DataScannerViewController.isSupported,
                        isAvailable: DataScannerViewController.isAvailable
                    )
                }
            }
        }
        .onAppear { announcements.uncover(surface) }
        .onDisappear { announcements.close(surface) }
    }

    private func handlePayloads(_ payloads: [String]) -> Bool {
        switch state.receive(payloads: payloads) {
        case .accepted(let link):
            assert(state.hasAccepted)
            dismiss()
            onScan(link)
            return true
        case .invalid(let message):
            announcements.post(Spoken.error(message), on: surface)
            sensory.fire(.error)
            return false
        case .ignored:
            return false
        }
    }

    private func handleUnavailable(_ reason: QRScannerUnavailable) {
        if state.markUnavailable(reason) {
            announcements.post(Spoken.cameraUnavailable(reason.message), on: surface)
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
    let onPayloads: ([String]) -> Bool
    let onUnavailable: (QRScannerUnavailable) -> Void

    func makeUIViewController(context: Context) -> QRScannerHostController {
        QRScannerHostController(onPayloads: onPayloads, onUnavailable: onUnavailable)
    }

    func updateUIViewController(_ uiViewController: QRScannerHostController, context: Context) {
        uiViewController.updateCallbacks(onPayloads: onPayloads, onUnavailable: onUnavailable)
    }

    static func dismantleUIViewController(
        _ uiViewController: QRScannerHostController, coordinator: ()
    ) {
        uiViewController.teardown()
    }
}

private final class QRScannerHostController: UIViewController, DataScannerViewControllerDelegate {
    private var onPayloads: ([String]) -> Bool
    private var onUnavailable: (QRScannerUnavailable) -> Void
    private let scanner: DataScannerViewController
    private var isFinished = false

    init(
        onPayloads: @escaping ([String]) -> Bool,
        onUnavailable: @escaping (QRScannerUnavailable) -> Void
    ) {
        self.onPayloads = onPayloads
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

    func updateCallbacks(
        onPayloads: @escaping ([String]) -> Bool,
        onUnavailable: @escaping (QRScannerUnavailable) -> Void
    ) {
        self.onPayloads = onPayloads
        self.onUnavailable = onUnavailable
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
        guard !isFinished, !scanner.isScanning else { return }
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

    func teardown() {
        isFinished = true
        scanner.delegate = nil
        stop()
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
        guard !isFinished else { return }
        isFinished = true
        stop()
        onUnavailable(reason)
    }

    private func handle(_ items: [RecognizedItem], from scanner: DataScannerViewController) {
        guard !isFinished else { return }
        let bounded = items.prefix(QRScannerState.batchPayloadsMax)
        var payloads: [String] = []
        payloads.reserveCapacity(bounded.count)
        for item in bounded {
            if case .barcode(let barcode) = item,
                let payload = barcode.payloadStringValue
            {
                payloads.append(payload)
            }
        }
        guard !payloads.isEmpty else { return }
        if onPayloads(payloads) {
            isFinished = true
            if scanner.isScanning { scanner.stopScanning() }
        }
    }
}
