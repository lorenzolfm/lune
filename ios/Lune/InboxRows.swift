import LunePhone
import SwiftUI

struct InboxSectionHeader: View {
    let title: String
    let count: Int
    let tint: Color

    init(title: String, count: Int, tint: Color) {
        precondition(!title.isEmpty, "inbox section header title must not be empty")
        precondition(count >= 0, "inbox section header count must be non-negative")
        self.title = title
        self.count = count
        self.tint = tint
    }

    var body: some View {
        AdaptiveRowHeader(alignment: .firstTextBaseline) {
            Text(title)
        } trailing: {
            Text("\(count)")
                .font(.caption.weight(.semibold))
                .monospacedDigit()
                .foregroundStyle(tint)
                .padding(.horizontal, 6)
                .padding(.vertical, 2)
                .background(tint.opacity(0.16), in: Capsule())
                .textCase(nil)
        }
        .accessibilityElement(children: .combine)
        .accessibilityLabel("\(title), \(count)")
    }
}

struct ProjectSections<Row: View>: View {
    let agents: [Agent]
    @ViewBuilder let row: (Agent) -> Row

    var body: some View {
        let grouped = Dictionary(grouping: agents) { agent in
            ProjectSeat(machine: agent.machine, project: agent.placed?.project.id ?? 0)
        }
        let seats = grouped.keys.sorted {
            let left = grouped[$0]?.first?.placed?.project.name ?? ""
            let right = grouped[$1]?.first?.placed?.project.name ?? ""
            return (left, $0.machine, $0.project) < (right, $1.machine, $1.project)
        }
        ForEach(seats, id: \.self) { seat in
            let members = grouped[seat] ?? []
            Section {
                ForEach(members, id: \.self, content: row)
            } header: {
                AdaptiveRowHeader {
                    if let project = members.first?.placed?.project {
                        ProjectLabel(project: project)
                    } else {
                        Text("Outside projects")
                    }
                } trailing: {
                    MachineChip(name: seat.machine)
                }
                .textCase(nil)
            }
        }
    }
}

struct AgentRow: View {
    let agent: Agent
    let showProject: Bool
    let askPlace: AskPlace?
    let onOpenTerminal: (TerminalPlace) -> Void
    let onAsk: (AskPlace) -> Void

    var body: some View {
        Group {
            if let terminal = agent.terminal {
                NavigationLink(value: terminal) { row }
            } else {
                row
            }
        }
        .swipeActions(edge: .trailing, allowsFullSwipe: true) {
            if let terminal = agent.terminal {
                Button("Open terminal", systemImage: "terminal") {
                    onOpenTerminal(TerminalPlace(terminal: terminal, title: agent.name))
                }
                .tint(Palette.accent)
            }
            if let askPlace {
                Button("Ask here", systemImage: "bubble.left") {
                    onAsk(askPlace)
                }
                .tint(Palette.blue)
            }
        }
        .contextMenu {
            if let terminal = agent.terminal {
                Button("Open terminal", systemImage: "terminal") {
                    onOpenTerminal(TerminalPlace(terminal: terminal, title: agent.name))
                }
            }
            if let askPlace {
                Button("Ask here", systemImage: "bubble.left") {
                    onAsk(askPlace)
                }
            }
        }
    }

    private var row: some View {
        VStack(alignment: .leading, spacing: 7) {
            AdaptiveRowHeader {
                Label(
                    agent.name,
                    systemImage: agent.waits
                        ? "bubble.left.and.exclamationmark.bubble.right" : "bubble.left"
                )
                .font(.headline)
            } trailing: {
                if let since = agent.since {
                    Text(since, style: .relative)
                        .font(.caption)
                        .foregroundStyle(Palette.mute)
                        .monospacedDigit()
                }
            }
            HStack(spacing: 7) {
                StatusDot(tint: agent.mark.tint, status: agent.mark.words)
                    .accessibilityHidden(agent.mark.words == agent.status.words)
                Text(agent.status.words).lineLimit(2)
                if agent.mark.isNews { NewDot() }
            }
            .font(.subheadline)
            .foregroundStyle(Palette.status(waits: agent.waits))
            HStack {
                if showProject { MachineChip(name: agent.machine) }
                if let placed = agent.placed {
                    Text(
                        showProject
                            ? "\(placed.project.name) › \(placed.worktreeName)"
                            : placed.worktreeName)
                }
            }
            .font(.caption)
            .foregroundStyle(Palette.mute)
        }
    }
}
