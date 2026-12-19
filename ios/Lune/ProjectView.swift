import LunePhone
import SwiftUI

struct ProjectView: View {
    let seat: ProjectSeat
    @Environment(Luned.self) private var luned
    @State private var asking: AskPlace?
    @State private var startingAgent = false
    @State private var openedDestination: NewAgentDestination?
    @State private var tackling = false
    @State private var closing: Worktree?
    @State private var closings: Set<UInt64> = []
    @State private var flowCoordinator = FlowControlCoordinator()
    @State private var alert: ProjectAlert?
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
                            ViewRow(view: orchestrator.view, failed: failedBinding)
                        }
                    }
                    ForEach(project.holds.worktrees, id: \.id) { worktree in
                        Section {
                            ForEach(worktree.views, id: \.id) { view in
                                ViewRow(view: view, failed: failedBinding)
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
                                flowBusy: flowCoordinator.isBusy(
                                    WorktreeSeat(machine: seat.machine, worktree: worktree.id)),
                                performFlow: { performFlow($0, in: worktree) },
                                closes: !closings.contains(worktree.id),
                                close: { closing = worktree })
                        }
                    }
                }
                .refreshable { await luned.refresh() }
            } else {
                ContentUnavailableView(
                    "Project unavailable",
                    systemImage: "folder.badge.questionmark",
                    description: Text("Lune can’t find this project on \(seat.machine).")
                )
                .moonlit()
            }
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
                NavigationStack {
                    NewAgentView(machine: seat.machine, project: project) { destination in
                        startingAgent = false
                        openedDestination = destination
                    }
                }
            }
        }
        .navigationDestination(item: $openedDestination) {
            NewAgentDestinationView(destination: $0)
        }
        .sheet(isPresented: $tackling) {
            if let project {
                NavigationStack { WorkView(machine: seat.machine, project: project) }
            }
        }
        .confirmationDialog(
            "Close \(closing?.name ?? "the worktree")?", isPresented: closingShown,
            titleVisibility: .visible, presenting: closing
        ) { worktree in
            Button("Close the worktree and its views", role: .destructive) {
                let (closed, _) = closings.insert(worktree.id)
                precondition(closed)
                sensory.fire(.warning)
                Task {
                    do {
                        try await luned.close(worktree, on: seat.machine)
                    } catch {
                        fail(reason(error))
                    }
                    closings.remove(worktree.id)
                }
            }
        }
        .flowAbortConfirmation(
            flowCoordinator,
            onSensory: { sensory.fire($0) },
            onFailure: { alert = .failed($0) }
        )
        .alert(alert?.title ?? "", isPresented: alertShown, presenting: alert) { _ in
            Button("OK") {}
        } message: { shown in
            Text(shown.message)
        }
        .sensoryCue(sensory)
    }

    private func performFlow(_ action: ProjectFlowAction, in worktree: Worktree) {
        switch action {
        case .start(let interactive):
            assert(worktree.flow.canStartNew, "the worktree must offer a new flow")
            let worktreeSeat = WorktreeSeat(machine: seat.machine, worktree: worktree.id)
            flowCoordinator.runBusy(
                on: worktreeSeat,
                sensory: .impact(weight: .light),
                onSensory: { sensory.fire($0) },
                onFailure: { alert = .failed($0) },
                operation: {
                    let flow = try await luned.startFlow(
                        on: seat.machine, worktree: worktree.id, interactive: interactive)
                    if case .queued = flow.state {
                        alert = .queued(flow.detail ?? "Flow queued until a running flow ends.")
                    }
                }
            )
        case .control(let control, let harness, let flow):
            let target = FlowControlTarget(seat: seat, worktree: worktree, flow: flow)
            flowCoordinator.request(
                control,
                harness: harness,
                on: target,
                in: luned,
                onSensory: { sensory.fire($0) },
                onFailure: { alert = .failed($0) }
            )
        }
    }

    private var closingShown: Binding<Bool> {
        Binding(get: { closing != nil }, set: { if !$0 { closing = nil } })
    }

    private var failedBinding: Binding<String?> {
        Binding(
            get: {
                if case .failed(let why) = alert { why } else { nil }
            },
            set: { why in
                if let why {
                    fail(why)
                } else if case .failed = alert {
                    alert = nil
                }
            }
        )
    }

    private func fail(_ why: String) {
        alert = .failed(why)
        sensory.fire(.error)
    }

    private var alertShown: Binding<Bool> {
        Binding(get: { alert != nil }, set: { if !$0 { alert = nil } })
    }
}

private enum ProjectAlert {
    case failed(String)
    case queued(String)

    var title: String {
        switch self {
        case .failed: "luned did not do it"
        case .queued: "Flow queued"
        }
    }

    var message: String {
        switch self {
        case .failed(let why): why
        case .queued(let detail): detail
        }
    }
}

private enum ProjectFlowAction {
    case start(interactive: Bool)
    case control(FlowControl, harness: Harness? = nil, flow: Flow)
}

private struct WorktreeHeader: View {
    let worktree: Worktree
    let ask: () -> Void
    let flowBusy: Bool
    let performFlow: (ProjectFlowAction) -> Void
    let closes: Bool
    let close: () -> Void
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize

    var body: some View {
        HStack {
            VStack(alignment: .leading, spacing: Palette.Spacing.rowStack) {
                AdaptiveStack(spacing: Palette.Spacing.inline) {
                    Text(worktree.name)
                        .font(Palette.Typography.rowTitle)
                        .textCase(nil)
                    if let badge = badgeOf(tally: worktree.tally, folded: false) {
                        BadgeMark(badge: badge)
                    }
                }
                if let flow = worktree.flow.active {
                    FlowBadge(flow: flow)
                }
                let caption = [worktree.checkout?.words, worktree.seen.words].compactMap { $0 }
                if !caption.isEmpty {
                    Text(caption.joined(separator: " · "))
                        .font(Palette.Typography.metadata)
                        .textCase(nil)
                }
                if let flow = worktree.flow.active, flow.showsDetail, let detail = flow.detail {
                    Text(detail)
                        .font(Palette.Typography.metadata)
                        .foregroundStyle(Palette.flow(flow.state))
                        .textCase(nil)
                        .lineLimit(dynamicTypeSize.isAccessibilitySize ? nil : 2)
                } else if let why = worktree.flow.unread {
                    Label(why, systemImage: "exclamationmark.triangle")
                        .font(Palette.Typography.metadata)
                        .foregroundStyle(Palette.mute)
                        .textCase(nil)
                        .lineLimit(dynamicTypeSize.isAccessibilitySize ? nil : 2)
                }
            }
            Spacer()
            if flowBusy {
                Text("Updating…")
                    .font(.caption)
                    .foregroundStyle(Palette.mute)
                    .textCase(nil)
            }
            Menu {
                if let flow = worktree.flow.active, !flow.controls.isEmpty {
                    Section("Flow") {
                        FlowControlButtons(
                            controls: flow.controls,
                            disabled: flowBusy
                        ) { control, harness in
                            performFlow(.control(control, harness: harness, flow: flow))
                        }
                    }
                }
                if worktree.flow.canStartNew {
                    Section("Flow") {
                        Button("Start PR flow (auto)", systemImage: "bolt") {
                            performFlow(.start(interactive: false))
                        }
                        .disabled(flowBusy)
                        Button("Start PR flow (interactive)", systemImage: "play.circle") {
                            performFlow(.start(interactive: true))
                        }
                        .disabled(flowBusy)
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
    @Binding var failed: String?
    @Environment(Luned.self) private var luned
    @State private var closing = false
    @State private var sensory = SensoryCue()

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
                        close(terminal)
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
        .swipeActions {
            if let terminal = view.key {
                Button("Close", role: .destructive) {
                    close(terminal)
                }
                .disabled(closing)
            }
        }
        .sensoryCue(sensory)
    }

    private func close(_ terminal: TerminalKey) {
        guard !closing else { return }
        sensory.fire(.warning)
        closing = true
        Task {
            do {
                try await luned.close(terminal)
            } catch {
                failed = reason(error)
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
            VStack(alignment: .leading, spacing: Palette.Spacing.inline) {
                AdaptiveRowHeader {
                    HStack(alignment: .firstTextBaseline, spacing: Palette.Spacing.inline) {
                        if mark?.isNews == true { NewDot() }
                        Text(view.title)
                            .font(Palette.Typography.rowTitle)
                            .fontWeight(waits ? .bold : .regular)
                            .foregroundStyle(waits ? Palette.accent : Palette.text)
                    }
                } trailing: {
                    if let lastPass = view.orchestrator?.lastPass {
                        Text(lastPass, style: .relative)
                            .font(Palette.Typography.metadata)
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
                            .font(Palette.Typography.rowSubtitle)
                            .foregroundStyle(Palette.status(waits: waits))
                    }
                }
            }
        }
    }
}
