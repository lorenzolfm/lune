import Accessibility
import Foundation
import LunePhone
import SwiftUI
import Testing
import UIKit

@testable import Lune

@MainActor
struct PairingAnnouncementTests {
    private static let yieldsMax = 100

    @Test func fastPairingSuppressesBusyAnnouncement() async throws {
        try await withPairingLuned { luned in
            var posted: [Spoken] = []
            let sleeps = TestSleeps()
            let announcements = AnnouncementBus(
                deliver: { posted.append($0) },
                sleep: { try await sleeps.wait(for: $0) }
            )
            let coordinator = PairingCoordinator { _, _ in "desktop.tail1.ts.net" }
            let link = try #require(PairingLink(code: "lune://pair?host=desktop&token=tok"))

            let result = await coordinator.pair(
                link, luned: luned, sensory: SensoryBus(), announcements: announcements)
            sleeps.resumeAll()
            await Task.yield()

            #expect(result == .success("desktop.tail1.ts.net"))
            #expect(!coordinator.isPairing)
            #expect(posted == [Spoken.pairedMachine("desktop.tail1.ts.net")])
        }
    }

    @Test func slowPairingAnnouncesBusyBeforeCompletion() async throws {
        try await withPairingLuned { luned in
            var posted: [Spoken] = []
            var settleDurations: [Duration] = []
            let sleeps = TestSleeps()
            let announcements = AnnouncementBus(
                deliver: { posted.append($0) },
                sleep: { duration in
                    settleDurations.append(duration)
                    try await sleeps.wait(for: duration)
                }
            )
            let gate = ClaimGate()
            defer { gate.cancelIfWaiting() }
            let coordinator = PairingCoordinator { _, _ in try await gate.wait() }
            let link = try #require(PairingLink(code: "lune://pair?host=desktop&token=tok"))

            let pairingTask = Task {
                await coordinator.pair(
                    link, luned: luned, sensory: SensoryBus(), announcements: announcements)
            }
            await waitUntil { gate.isWaiting && !settleDurations.isEmpty }
            #expect(gate.isWaiting)
            #expect(settleDurations == [AnnouncementBus.busySettle])
            #expect(posted.isEmpty)

            sleeps.resumeAll()
            await waitUntil { !posted.isEmpty }
            #expect(posted == [Spoken.pairingMachine])

            gate.resume(with: .success("desktop.tail1.ts.net"))
            let result = await pairingTask.value
            #expect(result == .success("desktop.tail1.ts.net"))
            #expect(!coordinator.isPairing)
            #expect(
                posted == [Spoken.pairingMachine, Spoken.pairedMachine("desktop.tail1.ts.net")])
        }
    }

    @Test func fastPairingFailureCancelsPendingBusyAnnouncement() async throws {
        try await withPairingLuned { luned in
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
                link, luned: luned, sensory: SensoryBus(), announcements: announcements)
            sleeps.resumeAll()
            await Task.yield()

            guard case .failure(let failure) = result else {
                Issue.record("expected pairing failure")
                return
            }
            #expect(!coordinator.isPairing)
            #expect(posted == [Spoken.error(failure.message)])
        }
    }

    @Test func slowPairingFailureAnnouncesBusyBeforeError() async throws {
        try await withPairingLuned { luned in
            var posted: [Spoken] = []
            var settleDurations: [Duration] = []
            let sleeps = TestSleeps()
            let announcements = AnnouncementBus(
                deliver: { posted.append($0) },
                sleep: { duration in
                    settleDurations.append(duration)
                    try await sleeps.wait(for: duration)
                }
            )
            let gate = ClaimGate()
            defer { gate.cancelIfWaiting() }
            let coordinator = PairingCoordinator { _, _ in try await gate.wait() }
            let link = try #require(PairingLink(code: "lune://pair?host=desktop&token=expired"))

            let pairingTask = Task {
                await coordinator.pair(
                    link, luned: luned, sensory: SensoryBus(), announcements: announcements)
            }
            await waitUntil { gate.isWaiting && !settleDurations.isEmpty }
            #expect(gate.isWaiting)
            #expect(settleDurations == [AnnouncementBus.busySettle])

            sleeps.resumeAll()
            await waitUntil { !posted.isEmpty }
            #expect(posted == [Spoken.pairingMachine])

            gate.resume(
                with: .failure(
                    Unanswered.Refused(
                        why: Explained(summary: "Pairing token is invalid or expired.", detail: nil)
                    )
                )
            )
            let result = await pairingTask.value
            guard case .failure(let failure) = result else {
                Issue.record("expected pairing failure")
                return
            }
            #expect(!coordinator.isPairing)
            #expect(posted == [Spoken.pairingMachine, Spoken.error(failure.message)])
        }
    }

    @Test func concurrentPairingRejectsWithoutCancellingPendingBusyAnnouncement() async throws {
        try await withPairingLuned { luned in
            var posted: [Spoken] = []
            var settleDurations: [Duration] = []
            let sleeps = TestSleeps()
            let announcements = AnnouncementBus(
                deliver: { posted.append($0) },
                sleep: { duration in
                    settleDurations.append(duration)
                    try await sleeps.wait(for: duration)
                }
            )
            let gate = ClaimGate()
            defer { gate.cancelIfWaiting() }
            let coordinator = PairingCoordinator { _, _ in try await gate.wait() }
            let link = try #require(PairingLink(code: "lune://pair?host=desktop&token=tok"))

            let firstTask = Task {
                await coordinator.pair(
                    link, luned: luned, sensory: SensoryBus(), announcements: announcements)
            }
            await waitUntil { gate.isWaiting && !settleDurations.isEmpty }
            #expect(gate.isWaiting)
            #expect(settleDurations == [AnnouncementBus.busySettle])

            let duplicate = await coordinator.pair(
                link, luned: luned, sensory: SensoryBus(), announcements: announcements)
            #expect(
                duplicate == .failure(PairingFailure(message: "Pairing is already in progress.")))
            #expect(posted.isEmpty)

            sleeps.resumeAll()
            await waitUntil { !posted.isEmpty }
            #expect(posted == [Spoken.pairingMachine])

            gate.resume(with: .success("desktop.tail1.ts.net"))
            let result = await firstTask.value
            #expect(result == .success("desktop.tail1.ts.net"))
            #expect(
                posted == [Spoken.pairingMachine, Spoken.pairedMachine("desktop.tail1.ts.net")])
        }
    }

    @Test func pairingProgressOverlayFitsWithinNarrowWidthAcrossDynamicType() {
        let bounds = CGSize(width: 320, height: CGFloat.greatestFiniteMagnitude)
        let narrowBounds = CGSize(width: 160, height: bounds.height)
        let standardHost = UIHostingController(
            rootView: PairingProgressOverlay().dynamicTypeSize(.large))
        let accessibilityHost = UIHostingController(
            rootView: PairingProgressOverlay().dynamicTypeSize(.accessibility5))

        let standardSize = standardHost.sizeThatFits(in: bounds)
        let narrowStandardSize = standardHost.sizeThatFits(in: narrowBounds)
        let accessibilitySize = accessibilityHost.sizeThatFits(in: bounds)
        let narrowAccessibilitySize = accessibilityHost.sizeThatFits(in: narrowBounds)

        #expect(standardSize.width == bounds.width)
        #expect(standardSize.height > 0)
        #expect(narrowStandardSize.width == narrowBounds.width)
        #expect(narrowStandardSize.height == standardSize.height)
        #expect(accessibilitySize.width == bounds.width)
        #expect(accessibilitySize.height > standardSize.height)
        #expect(narrowAccessibilitySize.width == narrowBounds.width)
        #expect(narrowAccessibilitySize.height > accessibilitySize.height)
    }

    private func waitUntil(_ condition: @MainActor () -> Bool) async {
        for _ in 0..<Self.yieldsMax where !condition() {
            await Task.yield()
        }
    }

    private func withPairingLuned(_ body: (Luned) async throws -> Void) async throws {
        let suiteName = "lune-pairing-\(UUID().uuidString)"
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
        try await body(luned)
    }
}

@MainActor
struct QRScannerAnnouncementTests {
    @Test func cameraUnavailableFormatsAllDomainReasons() {
        let busyError = NSError(
            domain: "LuneTests",
            code: 1,
            userInfo: [NSLocalizedDescriptionKey: "  Camera hardware is busy.  "]
        )
        let startFailed = QRScannerUnavailable.from(startError: busyError)
        let blankError = NSError(
            domain: "LuneTests",
            code: 2,
            userInfo: [NSLocalizedDescriptionKey: "   \n  "]
        )
        let blankFallback = QRScannerUnavailable.from(startError: blankError)

        #expect(
            Spoken.cameraUnavailable(.unsupported)
                == Spoken(
                    "Error: Camera unavailable: \(QRScannerUnavailable.unsupported.message)", .high)
        )
        #expect(
            Spoken.cameraUnavailable(.cameraRestricted)
                == Spoken(
                    "Error: Camera unavailable: \(QRScannerUnavailable.cameraRestricted.message)",
                    .high)
        )
        #expect(
            Spoken.cameraUnavailable(startFailed)
                == Spoken("Error: Camera unavailable: Camera hardware is busy.", .high)
        )
        #expect(
            Spoken.cameraUnavailable(blankFallback)
                == Spoken.cameraUnavailable(.cameraRestricted)
        )
    }

    @Test func cameraUnavailableTracksInitialForegroundAndRuntimeTransitions() throws {
        let busyError = NSError(
            domain: "LuneTests",
            code: 1,
            userInfo: [NSLocalizedDescriptionKey: "Camera hardware is busy."]
        )
        let startFailed = QRScannerUnavailable.from(startError: busyError)

        var posted: [Spoken] = []
        let bus = AnnouncementBus(deliver: { posted.append($0) })
        let tracker = SettledAnnouncementTracker()
        let scanner = UUID()
        bus.uncover(scanner)

        var state = QRScannerState(initialUnavailable: .cameraRestricted)
        sync(state, tracker: tracker, surface: scanner, in: bus)
        #expect(posted == [Spoken.cameraUnavailable(.cameraRestricted)])

        state.refreshAvailability(isSupported: true, isAvailable: false)
        sync(state, tracker: tracker, surface: scanner, in: bus)
        #expect(posted.count == 1)

        state.refreshAvailability(isSupported: true, isAvailable: true)
        sync(state, tracker: tracker, surface: scanner, in: bus)
        state.refreshAvailability(isSupported: true, isAvailable: false)
        sync(state, tracker: tracker, surface: scanner, in: bus)
        #expect(
            posted == [
                Spoken.cameraUnavailable(.cameraRestricted),
                Spoken.cameraUnavailable(.cameraRestricted),
            ]
        )

        let marksFailedStart = state.markUnavailable(startFailed)
        #expect(marksFailedStart)
        sync(state, tracker: tracker, surface: scanner, in: bus)
        #expect(posted.last == Spoken.cameraUnavailable(startFailed))

        state.refreshAvailability(isSupported: true, isAvailable: true)
        sync(state, tracker: tracker, surface: scanner, in: bus)
        let link = try #require(PairingLink(code: "lune://pair?host=desktop&token=tok"))
        #expect(state.receive(payload: "lune://pair?host=desktop&token=tok") == .accepted(link))
        let marksAfterAccepting = state.markUnavailable(.cameraRestricted)
        #expect(!marksAfterAccepting)
        sync(state, tracker: tracker, surface: scanner, in: bus)
        #expect(posted.count == 3)
    }

    @Test func cameraUnavailableRespectsCoveredAndClosedSurfaces() {
        var posted: [Spoken] = []
        let bus = AnnouncementBus(deliver: { posted.append($0) })
        let tracker = SettledAnnouncementTracker()
        let scanner = UUID()
        let overlay = UUID()
        bus.uncover(scanner)
        bus.uncover(overlay)

        var state = QRScannerState()
        state.refreshAvailability(isSupported: true, isAvailable: false)
        sync(state, tracker: tracker, surface: scanner, in: bus)
        #expect(posted.isEmpty)

        bus.close(overlay)
        sync(state, tracker: tracker, surface: scanner, in: bus)
        #expect(posted == [Spoken.cameraUnavailable(.cameraRestricted)])

        bus.close(scanner)
        let closedState = QRScannerState(initialUnavailable: .unsupported)
        sync(closedState, tracker: tracker, surface: scanner, in: bus)
        #expect(posted.count == 1)
    }

    private func sync(
        _ state: QRScannerState,
        tracker: SettledAnnouncementTracker,
        surface: UUID,
        in bus: AnnouncementBus
    ) {
        tracker.sync(
            state.unavailable.map { SettledSpoken(Spoken.cameraUnavailable($0)) },
            isActive: true,
            surface: surface,
            in: bus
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
        precondition(continuation == nil, "ClaimGate only supports one waiter at a time")
        return try await withCheckedThrowingContinuation { continuation in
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

    func cancelIfWaiting() {
        guard let continuation else { return }
        self.continuation = nil
        continuation.resume(throwing: CancellationError())
    }
}
