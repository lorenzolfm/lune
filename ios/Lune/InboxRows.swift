import LunePhone
import SwiftUI

struct InboxSectionHeader: View {
    let title: String
    let count: Int
    let hue: MoonlightHue

    init(title: String, count: Int, hue: MoonlightHue) {
        precondition(!title.isEmpty, "inbox section header title must not be empty")
        precondition(count >= 0, "inbox section header count must be non-negative")
        self.title = title
        self.count = count
        self.hue = hue
    }

    var body: some View {
        AdaptiveRowHeader(alignment: .firstTextBaseline) {
            Text(title)
        } trailing: {
            StatusPill("\(count)", hue: hue)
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

enum InboxRoute: Hashable {
    case agent(TerminalKey, initialMode: AgentSessionMode)
    case terminal(TerminalPlace)

    @ViewBuilder var page: some View {
        switch self {
        case .agent(let terminal, let initialMode):
            AgentSessionView(terminal: terminal, initialMode: initialMode)
        case .terminal(let place):
            TerminalPage(place: place)
        }
    }
}

enum AgentRowDestination: Hashable {
    case summary(TerminalKey)
    case terminal(TerminalPlace)

    init?(_ agent: Agent) {
        if let terminal = agent.seatedTerminal {
            self = .summary(terminal)
        } else if let terminal = agent.terminal {
            self = .terminal(TerminalPlace(terminal: terminal, title: agent.headline))
        } else {
            return nil
        }
    }

    var inboxRoute: InboxRoute {
        switch self {
        case .summary(let terminal): .agent(terminal, initialMode: .summary)
        case .terminal(let place): .terminal(place)
        }
    }

    var terminalDestination: InboxTerminalDestination {
        switch self {
        case .summary(let terminal): .session(terminal)
        case .terminal(let place): .terminal(place)
        }
    }
}

enum InboxTerminalDestination: Hashable {
    case session(TerminalKey)
    case terminal(TerminalPlace)

    var inboxRoute: InboxRoute {
        switch self {
        case .session(let terminal): .agent(terminal, initialMode: .terminal)
        case .terminal(let place): .terminal(place)
        }
    }

    static func forAgent(_ agent: Agent) -> Self? {
        AgentRowDestination(agent)?.terminalDestination
    }

    static func forNeed(_ need: Need, title: String, in index: IndexedModel?) -> Self? {
        guard let terminal = need.terminal else { return nil }
        if index?.agent(at: terminal) != nil {
            return .session(terminal)
        }
        return .terminal(TerminalPlace(terminal: terminal, title: title))
    }
}

struct AgentRowLink<Label: View>: View {
    let destination: AgentRowDestination?
    let label: () -> Label

    init(agent: Agent, @ViewBuilder label: @escaping () -> Label) {
        destination = AgentRowDestination(agent)
        self.label = label
    }

    init(destination: AgentRowDestination?, @ViewBuilder label: @escaping () -> Label) {
        self.destination = destination
        self.label = label
    }

    var body: some View {
        if let destination {
            NavigationLink(value: destination.inboxRoute, label: label)
        } else {
            label()
        }
    }
}

struct NeedRow: View {
    let need: Need
    @Binding var failed: ActionFailure?
    @Environment(Luned.self) private var luned
    @Environment(SensoryBus.self) private var sensory
    @Environment(AnnouncementBus.self) private var announcements
    @State private var resolution: Resolution = .open

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if let destination = InboxTerminalDestination.forNeed(
                need, title: title, in: luned.indexed)
            {
                NavigationLink(value: destination.inboxRoute) { row }
            } else {
                row
            }
            triageBar
                .frame(minHeight: Palette.Spacing.touchTarget)
        }
        .swipeActions(edge: .trailing, allowsFullSwipe: false) {
            if canResolve {
                Button("Mark done", systemImage: "checkmark.circle") {
                    resolve()
                }
                .tint(Palette.fillAccent)
            }
        }
        .contextMenu {
            if canResolve {
                Button("Mark done", systemImage: "checkmark.circle") {
                    resolve()
                }
            }
        }
    }

    private var canResolve: Bool {
        MachineReachability.canMutate(
            reached: luned.isMachineReached(need.machine), busy: resolution != .open)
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
                    .foregroundStyle(canResolve ? Palette.accent : Palette.mute)
                    .touchTarget()
            }
            .buttonStyle(.borderless)
            .accessibilityLabel("Mark done: \(need.what)")
            .disabledWithoutOpeningRow(!canResolve)
        case .marking:
            InlineBusyLabel("Marking done…", announces: false)
        case .done:
            Label("Marked done", systemImage: "checkmark.circle.fill")
                .font(.subheadline.weight(.medium))
                .foregroundStyle(Palette.mute)
        }
    }

    private func resolve() {
        guard resolution == .open else { return }
        if let blocked = luned.blockedReason(on: need.machine) {
            failed = ActionFailure("Couldn’t mark done", detail: blocked)
            sensory.fire(.error)
            return
        }
        resolution = .marking
        let pending = announcements.post(
            Spoken.markingNeedDone, settles: AnnouncementBus.busySettle)
        Task {
            do {
                try await luned.needDone(need)
                resolution = .done
                announcements.post(Spoken.markedNeedDone)
                sensory.fire(.success)
            } catch {
                announcements.cancel(pending)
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
    let onOpenTerminal: (InboxTerminalDestination) -> Void
    let onAsk: (AskPlace) -> Void

    var body: some View {
        let destination = AgentRowDestination(agent)
        let terminalDestination = destination?.terminalDestination
        AgentRowLink(destination: destination) {
            row
        }
        .swipeActions(edge: .trailing, allowsFullSwipe: true) {
            if let terminalDestination {
                Button("Open terminal", systemImage: "terminal") {
                    onOpenTerminal(terminalDestination)
                }
                .tint(Palette.fillAccent)
            }
            if let askPlace {
                Button("Ask here", systemImage: "bubble.left") {
                    onAsk(askPlace)
                }
                .tint(Palette.fillBlue)
            }
        }
        .contextMenu {
            if let terminalDestination {
                Button("Open terminal", systemImage: "terminal") {
                    onOpenTerminal(terminalDestination)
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
                    agent.headline,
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
            AdaptiveStack(spacing: 7) {
                HStack(spacing: 7) {
                    StatusDot(
                        tint: agent.mark.tint,
                        status: agent.mark.words == agent.status.words ? nil : agent.mark.words
                    )
                    Text(agent.status.words).adaptiveLineLimit(2)
                }
                if agent.mark.isNews { StatusPill.new }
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
