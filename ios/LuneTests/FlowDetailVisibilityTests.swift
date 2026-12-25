import LunePhone
import Testing

@testable import Lune

@MainActor
struct FlowDetailVisibilityTests {
    private func flow(state: FlowState, detail: String? = "Checks failed") -> Flow {
        Flow(
            harness: .claudeCode,
            harnessNext: nil,
            flowName: "pr",
            title: nil,
            progress: "1/3",
            activeView: nil,
            since: nil,
            badge: "held",
            state: state,
            detail: detail,
            awaitingIdle: nil,
            limitResetsAt: nil,
            controls: [],
            interactive: false,
            overnight: false,
            pendingLandHold: nil,
            landHoldEditable: false,
            upNext: nil,
            startAfter: nil,
            landAfter: nil)
    }

    @Test func aFlowLeadsWithItsTitleAndStillShowsItsWorktree() {
        let titled = sampleFlowEntry(title: "Show what each ship flow is doing")
        #expect(titled.headline == "Show what each ship flow is doing")
        #expect(titled.placeLine == "lune · feature · mac")

        let untitled = sampleFlowEntry()
        #expect(untitled.headline == "feature")
        #expect(untitled.placeLine == "lune · mac")

        let same = sampleFlowEntry(title: "feature")
        #expect(same.placeLine == "lune · mac")
    }

    @Test func anInboxRowLeadsWithTheTitleOfTheFlowItsAgentWorksFor() {
        let title = "Show what each ship flow is doing"
        let working = sampleAgent(name: "claude", flowTitle: title)
        #expect(working.headline == title)
        #expect(sampleAgent(name: "claude").headline == "claude")

        let model = { (agent: Agent) in
            Model(machines: [], inbox: [agent], flows: [], needs: [], subscriptions: [])
        }
        #expect(!sameModel(model(working), model(sampleAgent(name: "claude"))))
    }

    @Test func dismissedHeldAndPausedNoticesHideDetail() {
        let heldActive = FlowState.held(noticeDismissed: false)
        let heldDismissed = FlowState.held(noticeDismissed: true)
        let pausedActive = FlowState.paused(noticeDismissed: false)
        let pausedDismissed = FlowState.paused(noticeDismissed: true)

        #expect(!heldActive.isNoticeDismissed)
        #expect(flow(state: heldActive).showsDetail)

        #expect(heldDismissed.isNoticeDismissed)
        #expect(!flow(state: heldDismissed).showsDetail)

        #expect(!pausedActive.isNoticeDismissed)
        #expect(flow(state: pausedActive).showsDetail)

        #expect(pausedDismissed.isNoticeDismissed)
        #expect(!flow(state: pausedDismissed).showsDetail)
    }

    @Test func onlyFlowsThatWaitAreGroupedUnderNeedsYou() {
        let groups: [(FlowState, FlowGroup)] = [
            (.held(noticeDismissed: false), .needsYou),
            (.held(noticeDismissed: true), .paused),
            (.paused(noticeDismissed: false), .needsYou),
            (.paused(noticeDismissed: true), .paused),
            (.waitingInteractive, .needsYou),
            (.confirmMerge, .needsYou),
            (.waitingForGithub, .waiting),
            (.waitingForAgentQuota, .waiting),
            (.running, .running),
            (.landing, .landing),
            (.queued, .upNext),
            (.merged, .done),
            (.readyToMerge, .done),
            (.reviewed, .done),
        ]
        for (state, group) in groups {
            #expect(state.group == group)
            #expect((state.group == .needsYou) == state.waits())
        }
    }

    @Test func nonDismissibleStatesReportNotDismissedAndExpectedHeaderDetailVisibility() {
        let detailStates: [FlowState] = [
            .confirmMerge, .queued, .waitingForGithub, .waitingForAgentQuota,
        ]
        for state in detailStates {
            #expect(!state.isNoticeDismissed)
            #expect(flow(state: state).showsDetail)
        }

        let compactStates: [FlowState] = [
            .running, .landing, .waitingInteractive, .merged, .readyToMerge, .reviewed,
        ]
        for state in compactStates {
            #expect(!state.isNoticeDismissed)
            #expect(!flow(state: state).showsDetail)
        }
    }
}
