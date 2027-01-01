import Accessibility
import LunePhone
import SwiftUI
import Testing

@testable import Lune

@MainActor
struct LandHoldValidationTests {
    private func editableEntry(worktree: UInt64, name: String) -> FlowEntry {
        FlowEntry(
            machine: "mac",
            project: ProjectTag(id: 1, name: "lune", colour: .blue),
            worktree: worktree,
            worktreeName: name,
            flow: Flow(
                harness: .claudeCode,
                harnessNext: nil,
                flowName: "pr",
                title: nil,
                progress: "1/3",
                activeView: nil,
                since: nil,
                badge: "running",
                state: .running,
                detail: nil,
                awaitingIdle: nil,
                limitResetsAt: nil,
                controls: [],
                interactive: false,
                overnight: false,
                pendingLandHold: nil,
                landHoldEditable: true,
                upNext: nil,
                startAfter: nil,
                landAfter: nil
            ),
            terminal: nil
        )
    }

    @Test func submitHoldEditPreservesPendingHoldEditWhenMachineIsOfflineOrMissing() async throws {
        let entry = editableEntry(worktree: 11, name: "feat-offline-hold")
        let target = FlowControlTarget(entry: entry)
        let cases: [(machines: [Machine], reason: String)] = [
            (
                [emptyMachine("mac", reached: .unreached(why: Explained("lost"), since: nil))],
                "mac is offline. Try again when it reconnects."
            ),
            (
                [emptyMachine("mac", reached: .reaching)],
                "Still reaching mac. Try again when it connects."
            ),
            ([], "The phone no longer shows mac."),
        ]

        for (machines, expectedReason) in cases {
            var failures: [String] = []
            let feedback = FlowControlFeedback(
                announcements: AnnouncementBus(),
                onSensory: { _ in },
                onFailure: { failures.append($0) }
            )
            try await withLuned(watching: "mac", machines: machines, flows: [entry]) { luned in
                let coordinator = FlowControlCoordinator()
                coordinator.beginHoldEdit(on: target)
                #expect(coordinator.pendingHoldEdit == target)

                coordinator.submitHoldEdit(
                    of: target,
                    landHold: .manual(reason: "wait for staging"),
                    in: luned,
                    feedback: feedback
                )

                #expect(coordinator.pendingHoldEdit == target)
                #expect(failures == [expectedReason])
                #expect(!coordinator.isBusy(target.seat))
            }
        }
    }

    @Test func submitHoldEditPreservesPendingHoldEditWhenSeatIsBusy() async throws {
        let entry = editableEntry(worktree: 12, name: "feat-busy-hold")
        let target = FlowControlTarget(entry: entry)
        var failures: [String] = []
        let feedback = FlowControlFeedback(
            announcements: AnnouncementBus(), onSensory: { _ in },
            onFailure: { failures.append($0) }
        )

        try await withLuned(
            watching: "mac", machines: [emptyMachine("mac", reached: .reached)], flows: [entry]
        ) { luned in
            let coordinator = FlowControlCoordinator()
            coordinator.beginHoldEdit(on: target)
            let (gate, continuation) = AsyncStream<Void>.makeStream()
            defer { continuation.finish() }
            coordinator.runBusy(
                on: target.seat, sensory: .impact(weight: .light),
                busyAnnouncement: Spoken("Busy…", .low), feedback: feedback
            ) {
                var iterator = gate.makeAsyncIterator()
                _ = await iterator.next()
                return nil
            }
            #expect(coordinator.isBusy(target.seat))

            coordinator.submitHoldEdit(
                of: target, landHold: .manual(reason: "wait for staging"), in: luned,
                feedback: feedback)

            #expect(coordinator.pendingHoldEdit == target)
            #expect(failures.isEmpty)
            #expect(coordinator.isBusy(target.seat))

            continuation.finish()
            for _ in 0..<200 where coordinator.isBusy(target.seat) {
                try? await Task.sleep(for: .milliseconds(5))
            }
            #expect(!coordinator.isBusy(target.seat))
        }
    }

    @Test func landAfterResolutionDistinguishesEmptyValidAndInvalidInput() {
        let prURL = "https://github.com/lorenzolfm/lune/pull/1606"
        let issueURL = "https://github.com/lorenzolfm/lune/issues/1606"
        let expectedError = "Enter a pull request like #42 or a GitHub pull request URL."
        let activeEntry = editableEntry(worktree: 2, name: "feat-other")

        #expect(LandAfterChoice.typed("").resolved(among: []) == .empty)
        #expect(LandAfterChoice.typed("   \n\t ").resolved(among: []) == .empty)
        #expect(LandAfterChoice.typed("#42").resolved(among: []) == .valid(.prNumber(number: 42)))
        #expect(LandAfterChoice.typed(prURL).resolved(among: []) == .valid(.prUrl(url: prURL)))
        #expect(
            LandAfterChoice.flow(worktree: 2).resolved(among: [activeEntry])
                == .valid(.worktree(id: 2)))
        #expect(LandAfterChoice.flow(worktree: 2).resolved(among: []) == .empty)

        #expect(LandAfterChoice.typed("").validationError == nil)
        #expect(LandAfterChoice.typed("   \n\t ").validationError == nil)
        #expect(LandAfterChoice.typed("#42").validationError == nil)
        #expect(LandAfterChoice.typed(prURL).validationError == nil)
        #expect(LandAfterChoice.flow(worktree: 2).validationError == nil)

        #expect(LandAfterChoice.typed("#0").resolved(among: []) == .invalid(expectedError))
        #expect(LandAfterChoice.typed("#abc").resolved(among: []) == .invalid(expectedError))
        #expect(
            LandAfterChoice.typed("https://example.com/pull/1606").resolved(among: [])
                == .invalid(expectedError))
        #expect(LandAfterChoice.typed(issueURL).resolved(among: []) == .invalid(expectedError))
    }

    @Test func landHoldSheetReachDistinguishesReachedAwayAndMissingMachines() {
        let reached = MachineReach(name: "mac", via: "mac", reached: .reached)
        let reaching = MachineReach(name: "mac", via: "mac", reached: .reaching)
        let offline = MachineReach(
            name: "mac", via: "mac", reached: .unreached(why: Explained("lost"), since: nil))

        #expect(LandHoldSheetReach(machine: "mac", reach: reached) == .reached)
        #expect(LandHoldSheetReach(machine: "mac", reach: reached).isReached)
        #expect(
            LandHoldSheetReach(machine: "mac", reach: reaching)
                == .away(AwayMachine(name: "mac", via: "mac", status: .reaching)))
        #expect(!LandHoldSheetReach(machine: "mac", reach: reaching).isReached)
        #expect(
            LandHoldSheetReach(machine: "mac", reach: offline)
                == .away(
                    AwayMachine(
                        name: "mac", via: "mac",
                        status: .unreached(why: Explained("lost"), since: nil))))
        #expect(!LandHoldSheetReach(machine: "mac", reach: offline).isReached)
        #expect(
            LandHoldSheetReach(machine: "mac", reach: nil)
                == .missing("The phone no longer shows mac."))
        #expect(!LandHoldSheetReach(machine: "mac", reach: nil).isReached)
    }

    @Test func landAfterFooterMentionsActiveFlowsOnlyWhenAvailable() {
        let withFlows = LandAfterChoice.footerText(hasActiveFlows: true)
        let withoutFlows = LandAfterChoice.footerText(hasActiveFlows: false)
        let expectedWithFlows =
            "Enter #N or a GitHub pull request URL, or pick an active flow below."
        #expect(withFlows == expectedWithFlows)
        #expect(withoutFlows == "Enter #N or a GitHub pull request URL.")
        #expect(!withoutFlows.contains("active flow"))
    }
}
