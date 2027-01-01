import Foundation
import LunePhone
import Testing
import VisionKit

@testable import Lune

@MainActor
struct PairingTests {
    @Test func parsesValidPairingURLAndQRCode() throws {
        let url = try #require(
            URL(string: "lune://pair?host=desktop.tail1.ts.net&token=abc123_XYZ-9")
        )
        let fromURL = try #require(PairingLink(url: url))
        #expect(fromURL.host == "desktop.tail1.ts.net")
        #expect(fromURL.token == "abc123_XYZ-9")

        let fromCode = try #require(
            PairingLink(code: "  lune://pair?host=mac-mini&token=tok_42  ")
        )
        #expect(fromCode.host == "mac-mini")
        #expect(fromCode.token == "tok_42")
    }

    @Test func rejectsMalformedPairingLinks() throws {
        let wrongScheme = try #require(URL(string: "https://pair?host=mac&token=abc"))
        let wrongHost = try #require(URL(string: "lune://open?host=mac&token=abc"))
        let missingToken = try #require(URL(string: "lune://pair?host=mac"))
        let missingHost = try #require(URL(string: "lune://pair?token=abc"))
        let emptyHost = try #require(URL(string: "lune://pair?host=&token=abc"))
        let emptyToken = try #require(URL(string: "lune://pair?host=mac&token="))
        let extraPath = try #require(URL(string: "lune://pair/extra?host=mac&token=abc"))
        let spacedHost = try #require(URL(string: "lune://pair?host=my%20mac&token=abc"))

        #expect(!PairingLink.isPairingURL(wrongScheme))
        #expect(!PairingLink.isPairingURL(wrongHost))
        #expect(PairingLink.isPairingURL(missingToken))
        #expect(PairingLink(url: wrongScheme) == nil)
        #expect(PairingLink(url: wrongHost) == nil)
        #expect(PairingLink(url: missingToken) == nil)
        #expect(PairingLink(url: missingHost) == nil)
        #expect(PairingLink(url: emptyHost) == nil)
        #expect(PairingLink(url: emptyToken) == nil)
        #expect(PairingLink(url: extraPath) == nil)
        #expect(PairingLink(url: spacedHost) == nil)
        #expect(PairingLink(code: "not a url") == nil)
    }

    @Test func coordinatorPairsAndAddsCanonicalHostToLuned() async throws {
        let suiteName = "lune-pairing-tests-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let luned = Luned(
            defaults: defaults,
            visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
            gatherWindow: .milliseconds(10),
            initialVisits: Visits.kept(visits: []),
            gatherCompute: { _ in nil },
            startWatch: { _, _ in }
        )
        let sensory = SensoryBus()
        let announcements = AnnouncementBus()
        let coordinator = PairingCoordinator { host, token in
            #expect(host == "desktop")
            #expect(token == "secret-token")
            return "desktop.tail1.ts.net"
        }

        let link = try #require(PairingLink(code: "lune://pair?host=desktop&token=secret-token"))
        let result = await coordinator.pair(
            link,
            luned: luned,
            sensory: sensory,
            announcements: announcements
        )
        #expect(result == .success("desktop.tail1.ts.net"))
        #expect(luned.hosts == ["desktop.tail1.ts.net"])
        #expect(coordinator.alertMessage == nil)
        #expect(!coordinator.isPairing)
    }

    @Test func coordinatorRefreshesExistingHostWithoutDuplicating() async throws {
        let suiteName = "lune-pairing-existing-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let luned = Luned(
            defaults: defaults,
            visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
            gatherWindow: .milliseconds(10),
            initialVisits: Visits.kept(visits: []),
            gatherCompute: { _ in nil },
            startWatch: { _, _ in }
        )
        try luned.add("desktop.tail1.ts.net")

        let coordinator = PairingCoordinator { _, _ in "desktop.tail1.ts.net" }
        let link = try #require(PairingLink(code: "lune://pair?host=desktop&token=tok"))
        let result = await coordinator.pair(
            link,
            luned: luned,
            sensory: SensoryBus(),
            announcements: AnnouncementBus()
        )
        #expect(result == .success("desktop.tail1.ts.net"))
        #expect(luned.hosts == ["desktop.tail1.ts.net"])
    }

    @Test func coordinatorRefreshesExistingShortNameHostWhenServerReturnsFQDN() async throws {
        let suiteName = "lune-pairing-short-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let luned = Luned(
            defaults: defaults,
            visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
            gatherWindow: .milliseconds(10),
            initialVisits: Visits.kept(visits: []),
            gatherCompute: { _ in nil },
            startWatch: { _, _ in }
        )
        try luned.add("desktop")

        let coordinator = PairingCoordinator { _, _ in "desktop.tail1.ts.net" }
        let link = try #require(
            PairingLink(code: "lune://pair?host=desktop.tail1.ts.net&token=tok")
        )
        let result = await coordinator.pair(
            link,
            luned: luned,
            sensory: SensoryBus(),
            announcements: AnnouncementBus()
        )
        #expect(result == .success("desktop"))
        #expect(luned.hosts == ["desktop"])
    }

    @Test func coordinatorSurfacesErrorsWhenClaimFails() async throws {
        let suiteName = "lune-pairing-error-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let luned = Luned(
            defaults: defaults,
            visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
            gatherWindow: .milliseconds(10),
            initialVisits: Visits.kept(visits: []),
            gatherCompute: { _ in nil },
            startWatch: { _, _ in }
        )
        let coordinator = PairingCoordinator { _, _ in
            throw Unanswered.Refused(
                why: Explained(summary: "Pairing token is invalid or expired.", detail: nil)
            )
        }
        let link = try #require(PairingLink(code: "lune://pair?host=desktop&token=expired"))
        let result = await coordinator.pair(
            link,
            luned: luned,
            sensory: SensoryBus(),
            announcements: AnnouncementBus(),
            presentAlertOnError: true
        )
        guard case .failure(let failure) = result else {
            Issue.record("expected pairing failure")
            return
        }
        #expect(failure.message.contains("invalid or expired"))
        #expect(coordinator.alertMessage == failure.message)
        #expect(luned.hosts.isEmpty)
    }
}

@MainActor
struct QRScannerTests {
    @Test func scannerMapsCameraUnavailabilityReasons() {
        #expect(
            QRScannerUnavailable.initial(isSupported: false, isAvailable: false) == .unsupported
        )
        #expect(
            QRScannerUnavailable.initial(isSupported: false, isAvailable: true) == .unsupported
        )
        #expect(!QRScannerUnavailable.unsupported.canOpenSettings)

        #expect(
            QRScannerUnavailable.initial(isSupported: true, isAvailable: false) == .cameraRestricted
        )
        #expect(QRScannerUnavailable.cameraRestricted.canOpenSettings)
        #expect(QRScannerUnavailable.initial(isSupported: true, isAvailable: true) == nil)

        #expect(QRScannerUnavailable.from(.unsupported) == .unsupported)
        #expect(QRScannerUnavailable.from(.cameraRestricted) == .cameraRestricted)
        #expect(
            QRScannerUnavailable.from(
                startError: DataScannerViewController.ScanningUnavailable.unsupported
            ) == .unsupported
        )
        #expect(
            QRScannerUnavailable.from(
                startError: DataScannerViewController.ScanningUnavailable.cameraRestricted
            ) == .cameraRestricted
        )

        let startError = NSError(
            domain: "LuneTests",
            code: 1,
            userInfo: [NSLocalizedDescriptionKey: "Camera hardware is busy."]
        )
        let mapped = QRScannerUnavailable.from(startError: startError)
        #expect(mapped.message == "Camera hardware is busy.")
        #expect(mapped.canOpenSettings)

        let blankStartError = NSError(
            domain: "LuneTests",
            code: 2,
            userInfo: [NSLocalizedDescriptionKey: "   \n "]
        )
        #expect(QRScannerUnavailable.from(startError: blankStartError) == .cameraRestricted)

        var state = QRScannerState()
        _ = state.receive(payload: "https://example.com")
        #expect(state.invalidNotice != nil)
        let markedUnavailable = state.markUnavailable(.cameraRestricted)
        #expect(markedUnavailable)
        let markedDuplicate = state.markUnavailable(.cameraRestricted)
        #expect(!markedDuplicate)
        #expect(state.unavailable == .cameraRestricted)
        #expect(state.invalidNotice == nil)
        #expect(state.receive(payload: "lune://pair?host=desktop&token=tok") == .ignored)
    }

    @Test func scannerIgnoresUnavailabilityAfterAcceptingLink() throws {
        var state = QRScannerState()
        let expected = try #require(
            PairingLink(code: "lune://pair?host=desktop.tail1.ts.net&token=tok_1")
        )

        let accepted = state.receive(payload: "lune://pair?host=desktop.tail1.ts.net&token=tok_1")
        #expect(accepted == .accepted(expected))
        let markedAfterAccept = state.markUnavailable(.cameraRestricted)
        #expect(!markedAfterAccept)
        #expect(state.hasAccepted)
        #expect(state.unavailable == nil)
        #expect(state.invalidNotice == nil)

        state.refreshAvailability(isSupported: true, isAvailable: false)
        #expect(state.hasAccepted)
        #expect(state.unavailable == nil)
    }

    @Test func scannerRefreshesAvailabilityOnForegroundRecovery() throws {
        var state = QRScannerState(initialUnavailable: .cameraRestricted)
        #expect(state.unavailable == .cameraRestricted)
        #expect(!state.isScanning)

        state.refreshAvailability(isSupported: true, isAvailable: false)
        #expect(state.unavailable == .cameraRestricted)

        state.refreshAvailability(isSupported: true, isAvailable: true)
        #expect(state.unavailable == nil)
        #expect(state.isScanning)

        let expected = try #require(PairingLink(code: "lune://pair?host=desktop&token=tok_3"))
        #expect(
            state.receive(payload: "lune://pair?host=desktop&token=tok_3") == .accepted(expected))
    }

    @Test func scannerBatchPrefersValidLinkAndBoundsErrors() throws {
        var state = QRScannerState()
        let expected = try #require(PairingLink(code: "lune://pair?host=desktop&token=tok_4"))

        let mixed = state.receive(payloads: [
            "https://example.com/stray",
            "lune://pair?host=desktop&token=tok_4",
        ])
        #expect(mixed == .accepted(expected))
        #expect(state.hasAccepted)
        #expect(state.invalidNotice == nil)

        var strayState = QRScannerState()
        let multiStray = strayState.receive(payloads: [
            "https://example.com/stray-1",
            "https://example.com/stray-2",
        ])
        #expect(multiStray == .invalid(QRScannerState.invalidLinkMessage))
        #expect(strayState.receive(payloads: ["https://example.com/stray-1"]) == .ignored)
        #expect(
            strayState.receive(payloads: ["https://example.com/stray-2"])
                == .invalid(QRScannerState.invalidLinkMessage)
        )

        var boundedState = QRScannerState()
        var overflowBatch = (0..<QRScannerState.batchPayloadsMax).map {
            "https://example.com/stray-\($0)"
        }
        overflowBatch.append("lune://pair?host=desktop&token=tok_5")
        #expect(
            boundedState.receive(payloads: overflowBatch)
                == .invalid(QRScannerState.invalidLinkMessage)
        )
        #expect(!boundedState.hasAccepted)
    }

    @Test func scannerAcceptsValidPairingLinkOnce() throws {
        var state = QRScannerState()
        let expected = try #require(
            PairingLink(code: "lune://pair?host=desktop.tail1.ts.net&token=tok_1")
        )

        let outcome = state.receive(payload: "  lune://pair?host=desktop.tail1.ts.net&token=tok_1 ")
        #expect(outcome == .accepted(expected))
        #expect(state.hasAccepted)
        #expect(state.invalidNotice == nil)
        #expect(
            state.receive(payload: "lune://pair?host=other&token=tok_2") == .ignored
        )
        #expect(state.receive(payload: "https://example.com/stray") == .ignored)
    }

    @Test func scannerRetainsSessionOnInvalidQRAndAcceptsLaterValidLink() throws {
        var state = QRScannerState()
        let invalidOutcome = state.receive(payload: "https://example.com/not-lune")
        #expect(invalidOutcome == .invalid(QRScannerState.invalidLinkMessage))
        #expect(!state.hasAccepted)
        #expect(state.invalidNotice == QRScannerState.invalidLinkMessage)

        let expected = try #require(PairingLink(code: "lune://pair?host=desktop&token=tok_2"))
        let accepted = state.receive(payload: "lune://pair?host=desktop&token=tok_2")
        #expect(accepted == .accepted(expected))
        #expect(state.hasAccepted)
        #expect(state.invalidNotice == nil)
    }

    @Test func scannerSuppressesDuplicateStrayPayloads() {
        var state = QRScannerState()
        #expect(
            state.receive(payload: "https://example.com/stray")
                == .invalid(QRScannerState.invalidLinkMessage)
        )
        #expect(state.receive(payload: "https://example.com/stray") == .ignored)
        #expect(state.receive(payload: "  https://example.com/stray \n") == .ignored)

        #expect(
            state.receive(payload: "wifi:S:Home;T:WPA;P:secret;;")
                == .invalid(QRScannerState.invalidLinkMessage)
        )
        state.dismissInvalidNotice()
        #expect(state.invalidNotice == nil)
        #expect(state.receive(payload: "wifi:S:Home;T:WPA;P:secret;;") == .ignored)
        #expect(
            state.receive(payload: "https://example.com/another-stray")
                == .invalid(QRScannerState.invalidLinkMessage)
        )
    }
}
