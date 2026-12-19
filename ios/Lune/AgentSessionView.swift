import LunePhone
import SwiftUI

private enum AgentSessionMode: Hashable {
    case summary
    case terminal
}

struct AgentSessionView: View {
    let terminal: TerminalKey
    @Environment(Luned.self) private var luned
    @State private var mode = AgentSessionMode.summary
    @State private var terminalMounted = false
    @State private var asking: AskPlace?

    var body: some View {
        let agent = luned.agent(at: terminal)
        VStack(spacing: 0) {
            Picker("Session view", selection: $mode) {
                Text("Summary").tag(AgentSessionMode.summary)
                Text("Terminal").tag(AgentSessionMode.terminal)
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .accessibilityLabel("Session view")
            .padding(.horizontal)
            .padding(.vertical, 8)
            .background(Palette.ink)

            ZStack {
                AgentView(terminal: terminal, isActive: mode == .summary)
                    .opacity(mode == .summary ? 1 : 0)
                    .allowsHitTesting(mode == .summary)
                    .accessibilityHidden(mode != .summary)
                if terminalMounted {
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
        .onAppear { luned.saw(terminal) }
        .onDisappear { luned.saw(terminal) }
        .onChange(of: mode) { _, selected in
            if selected == .terminal {
                terminalMounted = true
            }
            luned.saw(terminal)
        }
    }
}
