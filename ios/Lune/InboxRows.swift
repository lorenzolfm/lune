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

private struct OnMachine<Place: View>: View {
    let machine: String
    @ViewBuilder let place: Place

    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 6) {
                MachineChip(name: machine)
                place
            }
            VStack(alignment: .leading, spacing: 2) {
                MachineChip(name: machine)
                place
            }
        }
    }
}

struct FlowRow: View {
    private static let swipeControlsMax = 3

    let alert: FlowAlert
    let isBusy: Bool
    let onControl: (FlowControl) -> Void

    var body: some View {
        let swipe = FlowRow.swipeControls(from: alert.flow.controls)
        let primary = swipe.first { !$0.isDestructive }
        NavigationLink(value: ProjectSeat(machine: alert.machine, project: alert.project.id)) {
            VStack(alignment: .leading, spacing: 2) {
                AdaptiveRowHeader {
                    Text(alert.worktreeName).font(.headline)
                } trailing: {
                    if let since = alert.since {
                        Text(since, style: .relative)
                            .font(.caption)
                            .foregroundStyle(Palette.mute)
                            .monospacedDigit()
                    }
                }
                HStack(spacing: 6) {
                    FlowBadge(flow: alert.flow)
                    if isBusy {
                        ProgressView()
                            .controlSize(.small)
                            .accessibilityLabel("Updating flow")
                    }
                }
                OnMachine(machine: alert.machine) {
                    ProjectLabel(project: alert.project)
                        .font(.subheadline)
                        .foregroundStyle(Palette.mute)
                }
                if let detail = alert.flow.detail {
                    Text(detail)
                        .font(.subheadline)
                        .foregroundStyle(Palette.mute)
                        .lineLimit(2)
                }
            }
        }
        .swipeActions(edge: .trailing, allowsFullSwipe: false) {
            if !isBusy {
                ForEach(swipe, id: \.self) { control in
                    Button(control.title, systemImage: control.systemImage) {
                        onControl(control)
                    }
                    .tint(FlowRow.swipeTint(for: control, primary: primary))
                }
            }
        }
        .contextMenu {
            if !alert.flow.controls.isEmpty {
                ForEach(alert.flow.controls, id: \.self) { control in
                    Button(
                        control.title,
                        systemImage: control.systemImage,
                        role: control.isDestructive ? .destructive : nil
                    ) {
                        onControl(control)
                    }
                    .disabled(isBusy)
                }
            }
        }
    }

    private static func swipeControls(from controls: [FlowControl]) -> [FlowControl] {
        precondition(
            Set(controls).count == controls.count,
            "flow alert must not offer duplicate controls")
        guard !controls.isEmpty else { return [] }
        let destructive = controls.first(where: \.isDestructive)
        let nonDestructive = controls.filter { !$0.isDestructive }
        let nonDestructiveLimit = destructive == nil ? swipeControlsMax : swipeControlsMax - 1
        var chosen: [FlowControl] = []
        chosen.reserveCapacity(min(controls.count, swipeControlsMax))
        if let primary = nonDestructive.first {
            chosen.append(primary)
        }
        if chosen.count < nonDestructiveLimit,
            nonDestructive.contains(.dismissNotice),
            !chosen.contains(.dismissNotice)
        {
            chosen.append(.dismissNotice)
        }
        for control in nonDestructive {
            if chosen.count == nonDestructiveLimit {
                break
            }
            if !chosen.contains(control) {
                chosen.append(control)
            }
        }
        if let destructive {
            chosen.append(destructive)
        }
        assert(chosen.count <= swipeControlsMax, "swipe controls exceed portrait cap")
        assert(Set(chosen).count == chosen.count, "swipe controls must be unique")
        assert(
            chosen.allSatisfy { controls.contains($0) },
            "swipe controls must come from offered controls")
        return chosen
    }

    private static func swipeTint(for control: FlowControl, primary: FlowControl?) -> Color {
        if control.isDestructive {
            return Palette.red
        }
        if control == primary {
            return Palette.accent
        }
        if control == .dismissNotice {
            return Palette.mute
        }
        return Palette.blue
    }
}

private struct AgentStatusRow: View {
    let agent: Agent

    var body: some View {
        let pillTint = agent.mark.tint
        let detailTint = Palette.status(waits: agent.waits)
        let label = agent.mark.words
        let detail = agent.status.words
        let showsDetail = !detail.isEmpty && detail.lowercased() != label.lowercased()
        if showsDetail {
            ViewThatFits(in: .horizontal) {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    pill(label, tint: pillTint)
                    summary(detail, tint: detailTint)
                }
                VStack(alignment: .leading, spacing: 2) {
                    pill(label, tint: pillTint)
                    summary(detail, tint: detailTint)
                }
            }
        } else {
            pill(label, tint: pillTint)
        }
    }

    private func pill(_ text: String, tint: Color) -> some View {
        Text(text)
            .font(.caption.weight(.semibold))
            .textCase(nil)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .foregroundStyle(tint)
            .background(tint.opacity(0.16), in: Capsule())
            .accessibilityHidden(true)
    }

    private func summary(_ text: String, tint: Color) -> some View {
        Text(text)
            .font(.subheadline)
            .foregroundStyle(tint)
            .lineLimit(2)
    }
}

struct AgentRow: View {
    let agent: Agent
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
        VStack(alignment: .leading, spacing: 2) {
            AdaptiveRowHeader {
                HStack(alignment: .firstTextBaseline) {
                    MarkColumns(mark: agent.mark)
                    Text(agent.name)
                        .font(.headline)
                        .foregroundStyle(agent.waits ? Palette.accent : Palette.text)
                }
            } trailing: {
                if let since = agent.since {
                    Text(since, style: .relative)
                        .font(.caption)
                        .foregroundStyle(Palette.mute)
                        .monospacedDigit()
                }
            }
            OnMachine(machine: agent.machine) {
                if let placed = agent.placed {
                    ProjectLabel(project: placed.project, worktree: placed.worktreeName)
                        .font(.subheadline)
                        .foregroundStyle(Palette.mute)
                }
            }
            AgentStatusRow(agent: agent)
        }
    }
}
