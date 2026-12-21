import LunePhone
import Testing

@testable import Lune

@MainActor
struct InboxTerminalRoutingTests {
    @Test func agentSessionModeMountsTerminalOnlyWhenStartingInTerminalMode() {
        let terminal = FakeTerminalKey(machine: "mac", visitKey: "1-100")

        #expect(!AgentSessionMode.summary.mountsTerminalInitially)
        #expect(AgentSessionMode.terminal.mountsTerminalInitially)
        #expect(AgentSessionView(terminal: terminal).initialMode == .summary)
        #expect(
            AgentSessionView(terminal: terminal, initialMode: .terminal).initialMode == .terminal)
        #expect(AgentSessionRoute(terminal: terminal).initialMode == .summary)
        #expect(
            AgentSessionRoute(terminal: terminal, initialMode: .terminal).initialMode == .terminal)
    }

    @Test func seatedAgentTerminalActionOpensAgentSessionInTerminalMode() {
        let terminal = FakeTerminalKey(machine: "mac", visitKey: "2-200")
        let agent = sampleAgent(terminal: terminal, name: "claude", seated: true)

        let destination = InboxTerminalDestination.forAgent(agent)
        switch destination {
        case .session(let route):
            #expect(route.terminal === terminal)
            #expect(route.initialMode == .terminal)
        case .terminal, nil:
            Issue.record("expected AgentSessionRoute for seated agent")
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
        let agent = sampleAgent(terminal: terminal, name: "orchestrator", seated: true)
        let model = Model(
            machines: [], inbox: [agent], flows: [], needs: [], subscriptions: [])
        let indexed = IndexedModel(model)
        let need = sampleNeed(terminal: terminal)

        let destination = InboxTerminalDestination.forNeed(
            need, title: "lune · Orchestrator", agent: indexed.agent(at: terminal))
        switch destination {
        case .session(let route):
            #expect(route.terminal === terminal)
            #expect(route.initialMode == .terminal)
        case .terminal, nil:
            Issue.record("expected AgentSessionRoute for agent-backed need")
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
            need, title: "Main orchestrator", agent: indexed.agent(at: terminal))
        switch destination {
        case .terminal(let place):
            #expect(place.terminal === terminal)
            #expect(place.title == "Main orchestrator")
        case .session, nil:
            Issue.record("expected TerminalPlace fallback for non-seated need")
        }
    }

    @Test func needWithoutTerminalHasNoDestination() {
        let need = sampleNeed(terminal: nil)
        #expect(
            InboxTerminalDestination.forNeed(need, title: "Main orchestrator", agent: nil) == nil)
    }
}
