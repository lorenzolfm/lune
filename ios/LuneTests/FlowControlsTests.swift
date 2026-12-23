import Accessibility
import Foundation
import LunePhone
import Testing

@testable import Lune

@MainActor
struct FlowControlsTests {
    private func flow(
        state: FlowState,
        harness: Harness? = .claudeCode,
        harnessNext: Harness? = nil,
        controls: [FlowControl] = [],
        overnight: Bool = false
    ) -> Flow {
        Flow(
            harness: harness,
            harnessNext: harnessNext,
            flowName: "pr",
            progress: "1/3",
            activeView: nil,
            since: nil,
            badge: "running",
            state: state,
            detail: nil,
            awaitingIdle: nil,
            limitResetsAt: nil,
            controls: controls,
            interactive: false,
            overnight: overnight,
            pendingLandHold: nil,
            landHoldEditable: false)
    }

    private func pausedFlow(
        noticeDismissed: Bool,
        detail: String? = nil,
        awaitingIdle: String? = nil,
        controls: [FlowControl] = []
    ) -> Flow {
        Flow(
            harness: .claudeCode,
            harnessNext: nil,
            flowName: "pr",
            progress: "1/3",
            activeView: nil,
            since: nil,
            badge: "paused",
            state: .paused(noticeDismissed: noticeDismissed),
            detail: detail,
            awaitingIdle: awaitingIdle,
            limitResetsAt: nil,
            controls: controls,
            interactive: false,
            overnight: false,
            pendingLandHold: nil,
            landHoldEditable: false)
    }

    @Test func activeNonDoneFlowsAllowHarnessSwitchingWithoutPausedControls() {
        let activeStates: [FlowState] = [
            .queued, .running, .landing, .waitingInteractive, .held(noticeDismissed: false),
            .confirmMerge,
        ]
        for state in activeStates {
            let active = flow(state: state, controls: [.retryStep, .pause, .abort])
            #expect(active.harnessSwitchMode == .active)
            #expect(active.canSwitchHarness)
            #expect(active.hasMenuActions)
            #expect(active.switchHarnessControl == .resume)
            #expect(active.acceptsHarnessSwitch(control: .resume, harness: .codex))
            #expect(!active.acceptsHarnessSwitch(control: .retryStep, harness: .codex))
            #expect(
                active.busySpoken(control: .resume, harness: .codex, worktree: "feat")
                    == Spoken("Switching harness on feat…", .low))
            #expect(
                active.completedSpoken(control: .resume, harness: .codex, worktree: "feat")
                    == Spoken("Switched harness on feat to Codex"))
        }

        let doneStates: [FlowState] = [.merged, .readyToMerge, .reviewed]
        for state in doneStates {
            let done = flow(state: state, controls: [])
            #expect(done.harnessSwitchMode == nil)
            #expect(!done.canSwitchHarness)
            #expect(done.switchHarnessControl == nil)
            #expect(!done.hasMenuActions)
            #expect(!done.acceptsHarnessSwitch(control: .resume, harness: .codex))
        }
    }

    @Test func pausedAndWaitLimitFlowsRequirePausedControlToSwitchHarness() {
        let pausedStates: [FlowState] = [
            .paused(noticeDismissed: false),
            .waitingForGithub,
            .waitingForAgentQuota,
        ]
        for state in pausedStates {
            let both = flow(state: state, controls: [.resume, .retryStep, .abort])
            #expect(both.harnessSwitchMode == .paused(.resume))
            #expect(both.canSwitchHarness)
            #expect(both.switchHarnessControl == .resume)
            #expect(both.acceptsHarnessSwitch(control: .resume, harness: .codex))
            #expect(both.acceptsHarnessSwitch(control: .retryStep, harness: .codex))
            #expect(
                both.busySpoken(control: .resume, harness: .codex, worktree: "feat")
                    == Spoken("Resuming feat…", .low))
            #expect(
                both.completedSpoken(control: .resume, harness: .codex, worktree: "feat")
                    == Spoken("Resumed feat with Codex"))

            let retryOnly = flow(state: state, controls: [.retryStep, .abort])
            #expect(retryOnly.harnessSwitchMode == .paused(.retryStep))
            #expect(retryOnly.canSwitchHarness)
            #expect(retryOnly.switchHarnessControl == .retryStep)
            #expect(!retryOnly.acceptsHarnessSwitch(control: .resume, harness: .codex))
            #expect(retryOnly.acceptsHarnessSwitch(control: .retryStep, harness: .codex))

            let takenOver = flow(state: state, controls: [.advance, .abort])
            #expect(takenOver.harnessSwitchMode == nil)
            #expect(!takenOver.canSwitchHarness)
            #expect(takenOver.switchHarnessControl == nil)
            #expect(!takenOver.acceptsHarnessSwitch(control: .resume, harness: .codex))
        }
    }

    @Test func overnightFlowsRejectDisallowedHarnesses() {
        let overnight = flow(state: .running, harness: .claudeCode, overnight: true)
        #expect(overnight.acceptsHarnessSwitch(control: .resume, harness: .claudeCode))
        #expect(overnight.acceptsHarnessSwitch(control: .resume, harness: .antigravity))
        #expect(!overnight.acceptsHarnessSwitch(control: .resume, harness: .codex))
        #expect(!overnight.acceptsHarnessSwitch(control: .resume, harness: .pi))
    }

    @Test func harnessOptionsAnnotateCurrentPendingAndOvernightRestrictions() {
        let pending = flow(state: .running, harness: .claudeCode, harnessNext: .codex)
        #expect(
            pending.harnessOptions == [
                HarnessOption(
                    harness: .claudeCode, title: "Claude · current (clears next)", isEnabled: true),
                HarnessOption(harness: .antigravity, title: "agy", isEnabled: true),
                HarnessOption(harness: .codex, title: "Codex · next", isEnabled: true),
                HarnessOption(harness: .pi, title: "Pi", isEnabled: true),
            ])

        let overnight = flow(state: .running, harness: .claudeCode, overnight: true)
        #expect(
            overnight.harnessOptions == [
                HarnessOption(harness: .claudeCode, title: "Claude · current", isEnabled: true),
                HarnessOption(harness: .antigravity, title: "agy", isEnabled: true),
                HarnessOption(
                    harness: .codex, title: "Codex · unavailable overnight", isEnabled: false),
                HarnessOption(harness: .pi, title: "Pi · unavailable overnight", isEnabled: false),
            ])
    }

    @Test func harnessTitlesMatchSpokenWords() {
        let switching = flow(state: .running, harness: .claudeCode, harnessNext: .antigravity)
        #expect(switching.harnessWords?.shown == "Claude → agy")
        #expect(switching.harnessWords?.spoken == "Claude, switching to agy")
        #expect(Harness.claudeCode.title == "Claude")
        #expect(Harness.codex.title == "Codex")
        #expect(Harness.pi.title == "Pi")
        #expect(Harness.antigravity.title == "agy")
    }

    @Test func awaitingIdleStaysVisibleWhenPauseNoticeIsDismissed() {
        let settling = pausedFlow(
            noticeDismissed: true,
            detail: "user paused",
            awaitingIdle: "current step is still ending",
            controls: [.abort]
        )
        #expect(!settling.showsDetail)
        #expect(settling.awaitingIdleText == "Waiting: current step is still ending")
        #expect(
            settling.awaitingIdleMenuText
                == "Recovery unavailable: current step is still ending")
        #expect(settling.hasMenuActions)

        let waitingOnly = pausedFlow(
            noticeDismissed: true,
            awaitingIdle: "a step is still opening",
            controls: []
        )
        #expect(waitingOnly.awaitingIdleText == "Waiting: a step is still opening")
        #expect(
            waitingOnly.awaitingIdleMenuText
                == "Recovery unavailable: a step is still opening")
        #expect(waitingOnly.hasMenuActions)

        let settled = pausedFlow(
            noticeDismissed: true,
            awaitingIdle: nil,
            controls: []
        )
        #expect(settled.awaitingIdleText == nil)
        #expect(settled.awaitingIdleMenuText == nil)
        #expect(!settled.hasMenuActions)
    }
}

extension FlowControlsTests {
    private func withLuned(
        machine: String, reached: Reached, flows: [FlowEntry], _ body: (Luned) async throws -> Void
    ) async throws {
        let suiteName = "lune-flow-controls-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }
        let host = Machine(
            name: machine, at: At(via: machine, on: nil), reached: reached,
            mainOrchestrator: nil, held: .kept(projects: []),
            tally: Tally(waiting: 0, dots: 0, busy: 0))
        let model = Model(
            machines: [host], inbox: [], flows: flows, needs: [], subscriptions: [])
        let luned = Luned(
            defaults: defaults,
            visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
            gatherWindow: .milliseconds(10),
            initialVisits: FakeVisits(),
            gatherCompute: { _ in model })
        _ = try? luned.add(machine)
        await luned.waitForGather()
        try await body(luned)
    }

    @Test func targetMatchesCurrentRequiresReachedMachine() async throws {
        let activeFlow = flow(state: .running, controls: [.pause, .abort])
        let entry = FlowEntry(
            machine: "mac",
            project: ProjectTag(id: 1, name: "lune", colour: .blue),
            worktree: 7,
            worktreeName: "feat",
            flow: activeFlow,
            terminal: nil
        )
        let target = FlowControlTarget(entry: entry)

        try await withLuned(machine: "mac", reached: .reached, flows: [entry]) { online in
            #expect(target.matchesCurrent(in: online, offering: .pause))
        }
        try await withLuned(machine: "mac", reached: .reaching, flows: [entry]) { reaching in
            #expect(!target.matchesCurrent(in: reaching, offering: .pause))
        }
        try await withLuned(
            machine: "mac",
            reached: .unreached(why: Explained("offline"), since: nil),
            flows: [entry]
        ) { offline in
            #expect(!target.matchesCurrent(in: offline, offering: .pause))
        }
    }

    @Test func coordinatorRejectsMutationsWhenMachineIsOffline() async throws {
        let activeFlow = flow(state: .running, controls: [.pause, .abort])
        let entry = FlowEntry(
            machine: "mac",
            project: ProjectTag(id: 1, name: "lune", colour: .blue),
            worktree: 7,
            worktreeName: "feat",
            flow: activeFlow,
            terminal: nil
        )
        let target = FlowControlTarget(entry: entry)
        try await withLuned(
            machine: "mac",
            reached: .unreached(why: Explained("offline"), since: nil),
            flows: [entry]
        ) { luned in
            let coordinator = FlowControlCoordinator()
            var failures: [String] = []
            let feedback = FlowControlFeedback(
                announcements: AnnouncementBus(),
                onSensory: { _ in },
                onFailure: { failures.append($0) }
            )

            coordinator.request(.pause, on: target, in: luned, feedback: feedback)
            coordinator.request(.abort, on: target, in: luned, feedback: feedback)
            coordinator.confirmAbort(of: target, in: luned, feedback: feedback)
            coordinator.submitHoldEdit(of: target, reason: "wait", in: luned, feedback: feedback)
            coordinator.clearHold(of: target, in: luned, feedback: feedback)

            #expect(failures.count == 5)
            #expect(failures.allSatisfy { $0.contains("mac is offline") })
            #expect(coordinator.pendingAbort == nil)
            #expect(!coordinator.isBusy(target.seat))
        }
    }
}
