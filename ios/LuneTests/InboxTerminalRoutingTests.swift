import LunePhone
import SwiftUI
import Testing

@testable import Lune

@MainActor
struct InboxTerminalRoutingTests {
    @Test func summaryDefersMountUntilFirstTerminalSelection() {
        var session = AgentSessionState()
        #expect(session.mode == .summary)
        #expect(!session.terminalMounted)
        session.mode = .summary
        #expect(!session.terminalMounted)
        session.mode = .terminal
        #expect(session.mode == .terminal)
        #expect(session.terminalMounted)
    }

    @Test func terminalStartsMountedAndStaysMountedAcrossSwitches() {
        var session = AgentSessionState(initialMode: .terminal)
        #expect(session.mode == .terminal)
        #expect(session.terminalMounted)
        session.mode = .summary
        #expect(session.mode == .summary)
        #expect(session.terminalMounted)
        session.mode = .summary
        #expect(session.terminalMounted)
        session.mode = .terminal
        #expect(session.mode == .terminal)
        #expect(session.terminalMounted)
    }

    @Test func sessionModeChangesOnSwitchAndStaysStableOnRepeatedSelection() {
        var session = AgentSessionState()
        let initial = session.mode
        session.mode = .summary
        #expect(session.mode == initial)

        let beforeTerminal = session.mode
        session.mode = .terminal
        #expect(session.mode != beforeTerminal)
        #expect(session.mode == .terminal)

        let activeTerminal = session.mode
        session.mode = .terminal
        #expect(session.mode == activeTerminal)

        let beforeSummary = session.mode
        session.mode = .summary
        #expect(session.mode != beforeSummary)
        #expect(session.mode == .summary)

        let activeSummary = session.mode
        session.mode = .summary
        #expect(session.mode == activeSummary)
    }

    @Test func seatedAgentTerminalActionOpensAgentSessionInTerminalMode() {
        let terminal = sampleTerminalKey(machine: "mac", id: 2, made: 200)
        let agent = sampleAgent(terminal: terminal, name: "claude", seated: true)

        let destination = InboxTerminalDestination.forAgent(agent)
        switch destination {
        case .session(let target):
            #expect(target === terminal)
        case .terminal, nil:
            Issue.record("expected agent session for seated agent")
        }
    }

    @Test func unseatedAgentTerminalActionFallsBackToTerminalPage() {
        let terminal = sampleTerminalKey(machine: "mac", id: 3, made: 300)
        let agent = sampleAgent(terminal: terminal, name: "codex", seated: false)

        let destination = InboxTerminalDestination.forAgent(agent)
        switch destination {
        case .terminal(let place):
            #expect(place.terminal === terminal)
            #expect(place.title == "codex")
        case .session, nil:
            Issue.record("expected TerminalPlace fallback for unseated agent")
        }
    }

    @Test func agentWithoutTerminalHasNoTerminalActionDestination() {
        let agent = sampleAgent(terminal: nil, seated: false)
        #expect(InboxTerminalDestination.forAgent(agent) == nil)
    }

    @Test func agentRowLinkRoutesSeatedAgentToSummary() {
        let terminal = sampleTerminalKey(machine: "mac", id: 7, made: 700)
        let agent = sampleAgent(terminal: terminal, name: "claude", seated: true)
        let link = AgentRowLink(agent: agent) { EmptyView() }

        guard let destination = link.destination, case .summary(let target) = destination else {
            Issue.record("expected summary tap destination for seated agent")
            return
        }
        #expect(target === terminal)
        guard case .session(let actionTarget) = destination.terminalDestination else {
            Issue.record("expected terminal-mode session action for seated agent")
            return
        }
        #expect(actionTarget === terminal)
    }

    @Test func agentRowLinkPushesTerminalPlaceForUnseatedAgent() {
        let terminal = sampleTerminalKey(machine: "mac", id: 8, made: 800)
        let agent = sampleAgent(
            terminal: terminal, name: "codex", flowTitle: "Fix routing", seated: false)
        let link = AgentRowLink(agent: agent) { EmptyView() }

        guard let destination = link.destination, case .terminal(let place) = destination else {
            Issue.record("expected TerminalPlace tap destination for unseated agent")
            return
        }
        #expect(place.terminal === terminal)
        #expect(place.title == "Fix routing")
        guard case .terminal(let actionPlace) = destination.terminalDestination else {
            Issue.record("expected TerminalPlace action for unseated agent")
            return
        }
        #expect(actionPlace.terminal === terminal)
        #expect(actionPlace.title == "Fix routing")
    }

    @Test func agentRowLinkLeavesAgentWithoutTerminalUnlinked() {
        let unseated = sampleAgent(terminal: nil, seated: false)
        let seatedWithoutTerminal = sampleAgent(terminal: nil, seated: true)
        #expect(AgentRowLink(agent: unseated) { EmptyView() }.destination == nil)
        #expect(AgentRowLink(agent: seatedWithoutTerminal) { EmptyView() }.destination == nil)
    }

    @Test func needRowRoutesSeatedAgentTerminalsToAgentSessionInTerminalMode() {
        let terminal = sampleTerminalKey(machine: "mac", id: 4, made: 400)
        let owner = sampleTerminalKey(machine: "mac", id: 4, made: 400)
        let agent = sampleAgent(terminal: owner, name: "orchestrator", seated: true)
        let model = Model(
            machines: [], inbox: [agent], flows: [], needs: [], subscriptions: [])
        let indexed = IndexedModel(model)
        let need = sampleNeed(terminal: terminal)

        let destination = InboxTerminalDestination.forNeed(
            need, title: "lune · Orchestrator", in: indexed)
        switch destination {
        case .session(let target):
            #expect(target === terminal)
        case .terminal, nil:
            Issue.record("expected agent session for agent-backed need")
        }
    }

    @Test func needRowFallsBackToTerminalPageWithoutSeatedAgent() {
        let terminal = sampleTerminalKey(machine: "mac", id: 5, made: 500)
        let unseated = sampleAgent(terminal: terminal, name: "orchestrator", seated: false)
        let model = Model(
            machines: [], inbox: [unseated], flows: [], needs: [], subscriptions: [])
        let indexed = IndexedModel(model)
        let need = sampleNeed(terminal: terminal)

        let destination = InboxTerminalDestination.forNeed(
            need, title: "Main orchestrator", in: indexed)
        switch destination {
        case .terminal(let place):
            #expect(place.terminal === terminal)
            #expect(place.title == "Main orchestrator")
        case .session, nil:
            Issue.record("expected TerminalPlace fallback for non-seated need")
        }
    }

    @Test func needRequiresBothMachineAndVisitToMatch() {
        let terminal = sampleTerminalKey(machine: "mac", id: 6, made: 600)
        let otherMachine = sampleTerminalKey(machine: "linux", id: 6, made: 600)
        let otherVisit = sampleTerminalKey(machine: "mac", id: 6, made: 601)
        let agents = [
            sampleAgent(machine: "linux", terminal: otherMachine),
            sampleAgent(terminal: otherVisit),
        ]
        let model = Model(
            machines: [], inbox: agents, flows: [], needs: [], subscriptions: [])
        let destination = InboxTerminalDestination.forNeed(
            sampleNeed(terminal: terminal), title: "Orchestrator", in: IndexedModel(model))
        guard case .terminal(let place) = destination else {
            Issue.record("expected standalone terminal on the original machine")
            return
        }
        #expect(place.terminal === terminal)
        #expect(place.title == "Orchestrator")
    }

    @Test func needWithoutTerminalHasNoDestination() {
        let need = sampleNeed(terminal: nil)
        #expect(
            InboxTerminalDestination.forNeed(need, title: "Main orchestrator", in: nil) == nil)
    }

    @Test func pushRouterOpensInboxTerminalAndGuardsDuplicatePushes() {
        let router = PushRouter()
        let firstKey = sampleTerminalKey(machine: "mac", id: 9, made: 900)
        let secondKey = sampleTerminalKey(machine: "mac", id: 10, made: 1000)
        let first = InboxTerminalDestination.session(firstKey)
        let second = InboxTerminalDestination.terminal(
            TerminalPlace(terminal: secondKey, title: "codex"))

        #expect(router.inboxPath.isEmpty)
        #expect(router.openInboxTerminal(first))
        #expect(router.inboxPath.count == 1)
        if case .agent(let opened, initialMode: .terminal)? = router.inboxPath.first {
            #expect(opened === firstKey)
        } else {
            Issue.record("expected terminal-mode agent route on inboxPath")
        }
        #expect(router.routeSequence == 0)

        #expect(!router.openInboxTerminal(first))
        #expect(!router.openInboxTerminal(second))
        #expect(router.inboxPath.count == 1)

        router.inboxPath.removeLast()
        #expect(router.inboxPath.isEmpty)
        #expect(router.openInboxTerminal(second))
        #expect(router.inboxPath.count == 1)
        if case .terminal(let place)? = router.inboxPath.first {
            #expect(place.terminal === secondKey)
            #expect(place.title == "codex")
        } else {
            Issue.record("expected standalone terminal route on inboxPath")
        }
    }
}
