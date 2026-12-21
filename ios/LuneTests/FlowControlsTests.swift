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
            limitResetsAt: nil,
            controls: controls,
            interactive: false,
            overnight: overnight)
    }

    @Test func activeNonDoneFlowsAllowHarnessSwitchingWithoutPausedControls() {
        let activeStates: [FlowState] = [
            .queued, .running, .landing, .waitingForGithub, .waitingForAgentQuota,
            .waitingInteractive, .confirmMerge,
        ]
        for state in activeStates {
            let active = flow(state: state, controls: [.pause, .abort])
            #expect(active.canSwitchHarness)
            #expect(active.hasMenuActions)
            #expect(active.switchHarnessControl == .resume)
        }

        let doneStates: [FlowState] = [.merged, .readyToMerge, .reviewed]
        for state in doneStates {
            let done = flow(state: state, controls: [])
            #expect(!done.canSwitchHarness)
            #expect(!done.hasMenuActions)
        }
    }

    @Test func pausedFlowsUnifyHarnessSwitchingUnderOneControl() {
        let both = flow(
            state: .paused(noticeDismissed: false),
            controls: [.resume, .retryStep, .abort])
        #expect(both.canSwitchHarness)
        #expect(both.switchHarnessControl == .resume)

        let retryOnly = flow(
            state: .paused(noticeDismissed: false),
            controls: [.retryStep, .abort])
        #expect(retryOnly.canSwitchHarness)
        #expect(retryOnly.switchHarnessControl == .retryStep)

        let takenOver = flow(
            state: .paused(noticeDismissed: false),
            controls: [.advance, .abort])
        #expect(!takenOver.canSwitchHarness)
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
}
