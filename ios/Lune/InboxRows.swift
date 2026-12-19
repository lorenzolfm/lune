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
                .font(Palette.Typography.badge)
                .monospacedDigit()
                .foregroundStyle(tint)
                .padding(.horizontal, Palette.Spacing.chipHorizontal)
                .padding(.vertical, Palette.Spacing.chipVertical)
                .background(tint.opacity(0.16), in: Capsule())
                .textCase(nil)
        }
        .accessibilityElement(children: .combine)
        .accessibilityLabel("\(title), \(count)")
    }
}

private struct AgentSection: Hashable {
    let machine: String
    let project: ProjectTag?

    init(_ agent: Agent) {
        machine = agent.machine
        project = agent.placed?.project
    }

    func precedes(_ other: Self) -> Bool {
        (project?.name ?? "", machine, project?.id ?? 0)
            < (other.project?.name ?? "", other.machine, other.project?.id ?? 0)
    }
}

private enum Resolution {
    case open
    case marking
    case done
}

struct NeedRow: View {
    let need: Need
    @Binding var failed: ActionFailure?
    @Environment(Luned.self) private var luned
    @Environment(SensoryBus.self) private var sensory
    @State private var resolution: Resolution = .open

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if let terminal = need.terminal {
                NavigationLink(value: TerminalPlace(terminal: terminal, title: title)) {
                    row
                }
            } else {
                row
            }
            triageBar
                .frame(minHeight: Palette.Spacing.touchTarget)
        }
        .swipeActions(edge: .trailing, allowsFullSwipe: false) {
            Button("Mark done", systemImage: "checkmark.circle") {
                resolve()
            }
            .tint(Palette.accent)
            .disabled(resolution != .open)
        }
        .contextMenu {
            Button("Mark done", systemImage: "checkmark.circle") {
                resolve()
            }
            .disabled(resolution != .open)
        }
    }

    private var title: String {
        need.project == "main" ? "Main orchestrator" : "\(need.project) · Orchestrator"
    }

    private var row: some View {
        VStack(alignment: .leading, spacing: 2) {
            AdaptiveRowHeader {
                Text(need.project)
                    .font(Palette.Typography.rowTitle)
                    .foregroundStyle(Palette.accent)
            } trailing: {
                if let since = need.since {
                    Text(since, style: .relative)
                        .font(Palette.Typography.metadata)
                        .foregroundStyle(Palette.mute)
                        .monospacedDigit()
                }
            }
            MachineChip(name: need.machine)
                .font(Palette.Typography.metadata)
                .foregroundStyle(Palette.mute)
            Text(need.what)
                .font(Palette.Typography.rowSubtitle)
                .foregroundStyle(Palette.text)
            Text("Do: \(need.action)")
                .font(Palette.Typography.rowSubtitle)
                .foregroundStyle(Palette.mute)
        }
    }

    @ViewBuilder
    private var triageBar: some View {
        switch resolution {
        case .open:
            Button(action: resolve) {
                Label("Mark done", systemImage: "checkmark.circle")
                    .font(.subheadline.weight(.medium))
                    .foregroundStyle(Palette.accent)
                    .touchTarget()
            }
            .buttonStyle(.borderless)
            .accessibilityLabel("Mark done: \(need.what)")
        case .marking:
            InlineBusyLabel("Marking done…")
        case .done:
            Label("Marked done", systemImage: "checkmark.circle.fill")
                .font(.subheadline.weight(.medium))
                .foregroundStyle(Palette.mute)
        }
    }

    private func resolve() {
        guard resolution == .open else { return }
        resolution = .marking
        Task {
            do {
                try await luned.needDone(need)
                resolution = .done
                sensory.fire(.success)
            } catch {
                failed = ActionFailure("Couldn’t mark done", detail: reason(error))
                sensory.fire(.error)
                resolution = .open
            }
        }
    }
}

struct ProjectSections<Row: View>: View {
    let agents: [Agent]
    @ViewBuilder let row: (Agent) -> Row

    var body: some View {
        let grouped = Dictionary(grouping: agents, by: AgentSection.init)
        let sections = grouped.sorted { $0.key.precedes($1.key) }
        ForEach(sections, id: \.key) { section in
            Section {
                ForEach(section.value, id: \.identity, content: row)
            } header: {
                AdaptiveRowHeader {
                    if let project = section.key.project {
                        ProjectLabel(project: project)
                    } else {
                        Text("Outside projects")
                    }
                } trailing: {
                    MachineChip(name: section.key.machine)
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
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize

    var body: some View {
        Group {
            if let terminal = agent.seatedTerminal {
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
                .font(Palette.Typography.rowTitle)
            } trailing: {
                if let since = agent.since {
                    Text(since, style: .relative)
                        .font(Palette.Typography.metadata)
                        .foregroundStyle(Palette.mute)
                        .monospacedDigit()
                }
            }
            HStack(spacing: 7) {
                StatusDot(tint: agent.mark.tint, status: agent.mark.words)
                    .accessibilityHidden(agent.mark.words == agent.status.words)
                Text(agent.status.words)
                    .lineLimit(dynamicTypeSize.isAccessibilitySize ? nil : 2)
                if agent.mark.isNews { NewDot() }
            }
            .font(Palette.Typography.rowSubtitle)
            .foregroundStyle(Palette.status(waits: agent.waits))
            AdaptiveStack {
                if showProject { MachineChip(name: agent.machine) }
                if let placed = agent.placed {
                    Text(
                        showProject
                            ? "\(placed.project.name) › \(placed.worktreeName)"
                            : placed.worktreeName)
                }
            }
            .font(Palette.Typography.metadata)
            .foregroundStyle(Palette.mute)
        }
    }
}
