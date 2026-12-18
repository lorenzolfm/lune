import LunePhone
import SwiftUI

struct ProjectView: View {
    let seat: ProjectSeat
    @Environment(Luned.self) private var luned
    @State private var asking: AskPlace?
    @State private var startingAgent = false
    @State private var tackling = false
    @State private var confirmation: DestructiveConfirmation?
    @State private var closings: Set<UInt64> = []
    @State private var flowBusy: Set<UInt64> = []
    @State private var failed: ActionFailure?
    @State private var queuedFlow: String?
    @State private var sensory = SensoryCue()

    var body: some View {
        let project = luned.project(at: seat)
        Group {
            if let project {
                MoonList {
                    if let why = project.holds.unlisted {
                        Section {
                            Label(why, systemImage: "exclamationmark.triangle")
                                .foregroundStyle(Palette.mute)
                        }
                    }
                    if let orchestrator = project.orchestrator {
                        Section {
                            ViewRow(view: orchestrator.view, failed: $failed)
                        }
                    }
                    ForEach(project.holds.worktrees, id: \.id) { worktree in
                        Section {
                            ForEach(worktree.views, id: \.id) { view in
                                ViewRow(view: view, failed: $failed)
                            }
                            if worktree.views.isEmpty {
                                ContentUnavailableView(
                                    "No views listed",
                                    systemImage: "rectangle.on.rectangle.slash",
                                    description: Text(
                                        "Start an agent or open a terminal in this worktree."))
                            }
                        } header: {
                            WorktreeHeader(
                                worktree: worktree,
                                ask: {
                                    asking = AskPlace(
                                        machine: seat.machine, target: .folder(worktree.folder),
                                        title: worktree.name)
                                },
                                flowEnabled: !flowBusy.contains(worktree.id),
                                performFlow: { performFlow($0, in: worktree) },
                                closes: !closings.contains(worktree.id),
                                close: { confirmClose(worktree) })
                        }
                    }
                }
            } else {
                ContentUnavailableView(
                    "Project unavailable",
                    systemImage: "folder.badge.questionmark",
                    description: Text("Lune can’t find this project on \(seat.machine).")
                )
                .moonlit()
            }
        }
        .alert("Flow queued", isPresented: queuedShown, presenting: queuedFlow) { _ in
            Button("OK") {}
        } message: { detail in
            Text(detail)
        }
        .navigationTitle(project?.tag.name ?? "Project")
        .toolbar {
            if project != nil {
                Menu("Start", systemImage: "plus") {
                    Button("New agent", systemImage: "sparkles") { startingAgent = true }
                    Button("Tackle issues and pulls", systemImage: "checklist") { tackling = true }
                }
            }
        }
        .sheet(item: $asking) { place in
            NavigationStack { AskView(place: place, opening: nil) }
        }
        .sheet(isPresented: $startingAgent) {
            if let project {
                NavigationStack { NewAgentView(machine: seat.machine, project: project) }
            }
        }
        .sheet(isPresented: $tackling) {
            if let project {
                NavigationStack { WorkView(machine: seat.machine, project: project) }
            }
        }
        .destructiveConfirmation($confirmation)
        .actionFailureAlert($failed)
        .sensoryCue(sensory)
    }

    private func confirmClose(_ worktree: Worktree) {
        guard !closings.contains(worktree.id) else { return }
        confirmation = DestructiveConfirmation.closeWorktree(worktree.name) {
            close(worktree)
        }
    }

    private func close(_ worktree: Worktree) {
        guard closings.insert(worktree.id).inserted else { return }
        sensory.fire(.warning)
        Task {
            do {
                try await luned.close(worktree, on: seat.machine)
                sensory.fire(.success)
            } catch {
                fail("Couldn’t close worktree", detail: reason(error))
            }
            closings.remove(worktree.id)
        }
    }

    private func performFlow(_ action: ProjectFlowAction, in worktree: Worktree) {
        if case .control(let control) = action, control.isDestructive {
            guard !flowBusy.contains(worktree.id) else { return }
            sensory.fire(.impact(weight: .light))
            confirmation = DestructiveConfirmation.abortFlow(on: worktree.name) {
                runFlow(.control(control), in: worktree)
            }
            return
        }
        runFlow(action, in: worktree)
    }

    private func runFlow(_ action: ProjectFlowAction, in worktree: Worktree) {
        let id = worktree.id
        guard flowBusy.insert(id).inserted else { return }
        switch action {
        case .start:
            assert(worktree.flow.canStartNew, "the worktree must offer a new flow")
            sensory.fire(.impact(weight: .light))
        case .control(let control):
            assert(
                worktree.flow.active?.controls.contains(control) == true,
                "the worktree must offer this control")
            sensory.fire(control.isDestructive ? .warning : .impact(weight: .light))
        }
        Task {
            defer {
                let removed = flowBusy.remove(id)
                assert(
                    removed != nil, "the worktree must stay busy until the flow request finishes")
            }
            do {
                switch action {
                case .start(let interactive):
                    let flow = try await luned.startFlow(
                        on: seat.machine, worktree: id, interactive: interactive)
                    if case .queued = flow.state {
                        queuedFlow = flow.detail ?? "Flow queued until a running flow ends."
                    }
                case .control(let control):
                    try await luned.controlFlow(on: seat.machine, worktree: id, control: control)
                    sensory.fire(.success)
                }
            } catch {
                let title =
                    switch action {
                    case .start: "Couldn’t start flow"
                    case .control(let control):
                        control.isDestructive ? "Couldn’t abort flow" : "Couldn’t update flow"
                    }
                fail(title, detail: reason(error))
            }
        }
    }

    private func fail(_ title: String, detail: String) {
        failed = ActionFailure(title, detail: detail)
        sensory.fire(.error)
    }

    private var queuedShown: Binding<Bool> {
        Binding(get: { queuedFlow != nil }, set: { if !$0 { queuedFlow = nil } })
    }
}

private enum ProjectFlowAction {
    case start(interactive: Bool)
    case control(FlowControl)
}

private struct WorktreeHeader: View {
    let worktree: Worktree
    let ask: () -> Void
    let flowEnabled: Bool
    let performFlow: (ProjectFlowAction) -> Void
    let closes: Bool
    let close: () -> Void

    var body: some View {
        HStack {
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(worktree.name)
                    if let badge = badgeOf(tally: worktree.tally, folded: false) {
                        BadgeMark(badge: badge)
                    }
                }
                if let flow = worktree.flow.active {
                    FlowBadge(flow: flow)
                }
                let caption = [worktree.checkout?.words, worktree.seen.words].compactMap { $0 }
                if !caption.isEmpty {
                    Text(caption.joined(separator: " · ")).font(.caption2).textCase(nil)
                }
                if let flow = worktree.flow.active, flow.showsDetail, let detail = flow.detail {
                    Text(detail)
                        .font(.caption2)
                        .foregroundStyle(Palette.flow(flow.state))
                        .textCase(nil)
                        .lineLimit(2)
                } else if let why = worktree.flow.unread {
                    Label(why, systemImage: "exclamationmark.triangle")
                        .font(.caption2)
                        .foregroundStyle(Palette.mute)
                        .textCase(nil)
                        .lineLimit(2)
                }
            }
            Spacer()
            Menu {
                if let flow = worktree.flow.active, !flow.controls.isEmpty {
                    Section("Flow") {
                        ForEach(flow.controls, id: \.self) { control in
                            Button(
                                control.title,
                                systemImage: control.systemImage,
                                role: control.isDestructive ? .destructive : nil
                            ) {
                                performFlow(.control(control))
                            }
                            .disabled(!flowEnabled)
                        }
                    }
                }
                if worktree.flow.canStartNew {
                    Section("Flow") {
                        Button("Start PR flow (auto)", systemImage: "bolt") {
                            performFlow(.start(interactive: false))
                        }
                        .disabled(!flowEnabled)
                        Button("Start PR flow (interactive)", systemImage: "play.circle") {
                            performFlow(.start(interactive: true))
                        }
                        .disabled(!flowEnabled)
                    }
                }
                Button("Ask here", systemImage: "bubble.left", action: ask)
                Button("Close worktree", systemImage: "xmark", role: .destructive, action: close)
                    .disabled(!closes)
            } label: {
                Image(systemName: "ellipsis.circle")
                    .accessibilityLabel("Worktree actions")
                    .touchTarget()
            }
        }
    }
}

struct ViewRow: View {
    let view: LuneView
    @Binding var failed: ActionFailure?
    @Environment(Luned.self) private var luned
    @Environment(SensoryBus.self) private var sensory
    @State private var closing = false
    @State private var confirmation: DestructiveConfirmation?

    var body: some View {
        let agent = view.key.flatMap { luned.agent(at: $0) }
        HStack {
            Group {
                if let agent, let terminal = agent.terminal {
                    NavigationLink(value: terminal) {
                        row(status: agent.status.words, symbol: "bubble.left")
                    }
                } else if let terminal = view.key {
                    NavigationLink(value: TerminalPlace(terminal: terminal, title: view.title)) {
                        row(status: view.found.words ?? view.command)
                    }
                } else {
                    row(status: view.found.words ?? view.command)
                }
            }
            if let terminal = view.key {
                Menu {
                    Button("Close", systemImage: "xmark", role: .destructive) {
                        confirmClose(terminal)
                    }
                    .disabled(closing)
                } label: {
                    Image(systemName: "ellipsis.circle")
                        .accessibilityLabel("Actions for \(view.title)")
                        .touchTarget()
                }
                .buttonStyle(.borderless)
            }
        }
        .swipeActions(edge: .trailing, allowsFullSwipe: false) {
            if let terminal = view.key {
                Button("Close", systemImage: "xmark", role: .destructive) {
                    confirmClose(terminal)
                }
                .disabled(closing)
            }
        }
        .contextMenu {
            if let terminal = view.key {
                Button("Close", systemImage: "xmark", role: .destructive) {
                    confirmClose(terminal)
                }
                .disabled(closing)
            }
        }
        .destructiveConfirmation($confirmation)
    }

    private func confirmClose(_ terminal: TerminalKey) {
        guard !closing else { return }
        confirmation = DestructiveConfirmation.closeView(view.title) {
            close(terminal)
        }
    }

    private func close(_ terminal: TerminalKey) {
        guard !closing else { return }
        sensory.fire(.warning)
        closing = true
        Task {
            do {
                try await luned.close(terminal)
                sensory.fire(.success)
            } catch {
                failed = ActionFailure("Couldn’t close \(view.title)", detail: reason(error))
                sensory.fire(.error)
            }
            closing = false
        }
    }

    private func row(status: String?, symbol: String = "terminal") -> some View {
        let mark = view.stamp?.mark
        let waits = mark == .waiting
        return HStack(alignment: .firstTextBaseline) {
            Image(systemName: view.orchestrator != nil ? "safari" : symbol)
                .foregroundStyle(Palette.mute)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 6) {
                AdaptiveRowHeader {
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        if mark?.isNews == true { NewDot() }
                        Text(view.title)
                            .fontWeight(waits ? .bold : .regular)
                            .foregroundStyle(waits ? Palette.accent : Palette.text)
                    }
                } trailing: {
                    if closing {
                        InlineBusyLabel("Closing…")
                    } else if let lastPass = view.orchestrator?.lastPass {
                        Text(lastPass, style: .relative)
                            .font(.caption)
                            .foregroundStyle(Palette.mute)
                            .monospacedDigit()
                    }
                }
                HStack(spacing: 7) {
                    if let mark {
                        StatusDot(tint: mark.tint, status: mark.words)
                            .accessibilityHidden(status == nil || status == mark.words)
                    }
                    if let label = status ?? mark?.words {
                        Text(label)
                            .font(.subheadline)
                            .foregroundStyle(Palette.status(waits: waits))
                    }
                }
            }
        }
    }
}
