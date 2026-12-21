import LunePhone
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

    @Test func seatedAgentTerminalActionOpensAgentSessionInTerminalMode() {
        let terminal = FakeTerminalKey(machine: "mac", visitKey: "2-200")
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
        let terminal = FakeTerminalKey(machine: "mac", visitKey: "3-300")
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

    @Test func needRowRoutesSeatedAgentTerminalsToAgentSessionInTerminalMode() {
        let terminal = FakeTerminalKey(machine: "mac", visitKey: "4-400")
        let owner = FakeTerminalKey(machine: "mac", visitKey: "4-400")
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
        let terminal = FakeTerminalKey(machine: "mac", visitKey: "5-500")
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
        let terminal = FakeTerminalKey(machine: "mac", visitKey: "6-600")
        let otherMachine = FakeTerminalKey(machine: "linux", visitKey: "6-600")
        let otherVisit = FakeTerminalKey(machine: "mac", visitKey: "6-601")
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
}
