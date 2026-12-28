import LunePhone
import SwiftUI

enum AgentSessionMode: Hashable {
    case summary
    case terminal
}

enum AgentSessionState: Equatable {
    case summary
    case terminal
    case summaryWithTerminal

    init(initialMode: AgentSessionMode = .summary) {
        switch initialMode {
        case .summary: self = .summary
        case .terminal: self = .terminal
        }
    }

    var mode: AgentSessionMode {
        get { self == .terminal ? .terminal : .summary }
        set {
            switch newValue {
            case .terminal: self = .terminal
            case .summary: self = terminalMounted ? .summaryWithTerminal : .summary
            }
        }
    }

    var terminalMounted: Bool { self != .summary }
}

struct AgentSessionView: View {
    let terminal: TerminalKey
    @Environment(Luned.self) private var luned
    @State private var session: AgentSessionState
    @State private var asking: AskPlace?

    init(terminal: TerminalKey, initialMode: AgentSessionMode = .summary) {
        self.terminal = terminal
        _session = State(initialValue: AgentSessionState(initialMode: initialMode))
    }

    private var mode: AgentSessionMode { session.mode }

    var body: some View {
        let agent = luned.agent(at: terminal)
        VStack(spacing: 0) {
            Picker("Session view", selection: $session.mode) {
                Text("Summary").tag(AgentSessionMode.summary)
                Text("Terminal").tag(AgentSessionMode.terminal)
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .accessibilityLabel("Session view")
            .sensoryFeedback(.selection, trigger: session.mode)
            .padding(.horizontal)
            .padding(.vertical, 8)
            .background(Palette.ink)

            ZStack {
                AgentView(terminal: terminal, isActive: mode == .summary)
                    .opacity(mode == .summary ? 1 : 0)
                    .allowsHitTesting(mode == .summary)
                    .accessibilityHidden(mode != .summary)
                if session.terminalMounted {
                    TerminalContent(terminal: terminal, isActive: mode == .terminal)
                        .opacity(mode == .terminal ? 1 : 0)
                        .allowsHitTesting(mode == .terminal)
                        .accessibilityHidden(mode != .terminal)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .moonlit()
        .navigationTitle(agent?.name ?? "Agent")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            if mode == .summary, let agent, let placed = agent.placed,
                let worktree = luned.worktree(placed.worktree, on: agent.machine)
            {
                Button("Ask here", systemImage: "bubble.left") {
                    asking = AskPlace(
                        machine: agent.machine, target: .folder(worktree.folder),
                        title: worktree.name)
                }
            }
        }
        .sheet(item: $asking) { place in
            NavigationStack { AskView(place: place, opening: nil) }
        }
        .dismissOnPushRoute($asking)
        .onAppear { luned.saw(terminal) }
        .onDisappear { luned.saw(terminal) }
        .onChange(of: mode) { luned.saw(terminal) }
    }
}
