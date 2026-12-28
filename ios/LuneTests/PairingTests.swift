import Foundation
import LunePhone
import Testing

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
            initialVisits: FakeVisits(),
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
            initialVisits: FakeVisits(),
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
            initialVisits: FakeVisits(),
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
            initialVisits: FakeVisits(),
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
