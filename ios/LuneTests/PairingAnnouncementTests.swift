import Accessibility
import Foundation
import LunePhone
import Testing

@testable import Lune

@MainActor
struct PairingAnnouncementTests {
    @Test func fastPairingSuppressesBusyAnnouncement() async throws {
        let suiteName = "lune-pairing-fast-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        var posted: [Spoken] = []
        let sleeps = TestSleeps()
        let announcements = AnnouncementBus(
            deliver: { posted.append($0) },
            sleep: { try await sleeps.wait(for: $0) }
        )
        let coordinator = PairingCoordinator { _, _ in "desktop.tail1.ts.net" }
        let link = try #require(PairingLink(code: "lune://pair?host=desktop&token=tok"))

        let result = await coordinator.pair(
            link,
            luned: makePairingLuned(defaults: defaults),
            sensory: SensoryBus(),
            announcements: announcements
        )
        sleeps.resumeAll()
        await Task.yield()

        #expect(result == .success("desktop.tail1.ts.net"))
        #expect(posted == [Spoken.pairedMachine("desktop.tail1.ts.net")])
    }

    @Test func slowPairingAnnouncesBusyBeforeCompletion() async throws {
        let suiteName = "lune-pairing-slow-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let luned = makePairingLuned(defaults: defaults)
        var posted: [Spoken] = []
        let sleeps = TestSleeps()
        let announcements = AnnouncementBus(
            deliver: { posted.append($0) },
            sleep: { try await sleeps.wait(for: $0) }
        )
        let gate = ClaimGate()
        let coordinator = PairingCoordinator { _, _ in try await gate.wait() }
        let link = try #require(PairingLink(code: "lune://pair?host=desktop&token=tok"))

        let pairingTask = Task {
            await coordinator.pair(
                link, luned: luned, sensory: SensoryBus(), announcements: announcements)
        }
        for _ in 0..<100 where !gate.isWaiting {
            await Task.yield()
        }
        #expect(gate.isWaiting)
        await Task.yield()
        #expect(posted.isEmpty)

        sleeps.resumeAll()
        await Task.yield()
        #expect(posted == [Spoken.pairingMachine])

        gate.resume(with: .success("desktop.tail1.ts.net"))
        let result = await pairingTask.value
        #expect(result == .success("desktop.tail1.ts.net"))
        #expect(posted == [Spoken.pairingMachine, Spoken.pairedMachine("desktop.tail1.ts.net")])
    }

    @Test func fastPairingFailureCancelsPendingBusyAnnouncement() async throws {
        let suiteName = "lune-pairing-fail-cancel-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        var posted: [Spoken] = []
        let sleeps = TestSleeps()
        let announcements = AnnouncementBus(
            deliver: { posted.append($0) },
            sleep: { try await sleeps.wait(for: $0) }
        )
        let coordinator = PairingCoordinator { _, _ in
            throw Unanswered.Refused(
                why: Explained(summary: "Pairing token is invalid or expired.", detail: nil)
            )
        }
        let link = try #require(PairingLink(code: "lune://pair?host=desktop&token=expired"))

        let result = await coordinator.pair(
            link,
            luned: makePairingLuned(defaults: defaults),
            sensory: SensoryBus(),
            announcements: announcements
        )
        sleeps.resumeAll()
        await Task.yield()

        guard case .failure(let failure) = result else {
            Issue.record("expected pairing failure")
            return
        }
        #expect(posted == [Spoken.error(failure.message)])
    }

    @Test func cameraUnavailableFormatsFallbackAndRespectsSurfaceGating() {
        #expect(
            Spoken.cameraUnavailable("Camera access denied")
                == Spoken("Error: Camera unavailable: Camera access denied", .high)
        )
        #expect(
            Spoken.cameraUnavailable("   \n  ")
                == Spoken("Error: Camera unavailable", .high)
        )
        #expect(
            Spoken.cameraUnavailable("")
                == Spoken("Error: Camera unavailable", .high)
        )

        var posted: [Spoken] = []
        let bus = AnnouncementBus(deliver: { posted.append($0) })
        let scanner = UUID()
        let overlay = UUID()

        bus.uncover(scanner)
        bus.post(Spoken.cameraUnavailable("Camera access denied"), on: scanner)
        #expect(posted == [Spoken("Error: Camera unavailable: Camera access denied", .high)])

        bus.uncover(overlay)
        bus.post(Spoken.cameraUnavailable("Covered failure"), on: scanner)
        #expect(posted.count == 1)

        bus.close(overlay)
        bus.close(scanner)
        bus.post(Spoken.cameraUnavailable("Closed failure"), on: scanner)
        #expect(posted.count == 1)
    }

    private func makePairingLuned(defaults: UserDefaults) -> Luned {
        Luned(
            defaults: defaults,
            visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
            gatherWindow: .milliseconds(10),
            initialVisits: FakeVisits(),
            gatherCompute: { _ in nil },
            startWatch: { _, _ in }
        )
    }
}

@MainActor
private final class ClaimGate {
    private var continuation: CheckedContinuation<String, Error>?

    var isWaiting: Bool {
        continuation != nil
    }

    func wait() async throws -> String {
        try await withCheckedThrowingContinuation { continuation in
            self.continuation = continuation
        }
    }

    func resume(with result: Result<String, Error>) {
        guard let continuation else {
            Issue.record("expected a pending claim")
            return
        }
        self.continuation = nil
        continuation.resume(with: result)
    }
}
