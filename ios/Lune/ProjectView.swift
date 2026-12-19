import LunePhone
import SwiftUI

struct ProjectView: View {
    let seat: ProjectSeat
    @Environment(Luned.self) private var luned
    @State private var asking: AskPlace?
    @State private var startingAgent = false
    @State private var tackling = false
    @State private var closing: Worktree?
    @State private var closings: Set<UInt64> = []
    @State private var flowBusy: Set<UInt64> = []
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
                                flowEnabled: !flowBusy.contains(worktree.id),
                                performFlow: { performFlow($0, in: worktree) },
                                closes: !closings.contains(worktree.id),
                                close: { closing = worktree })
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
        .alert(alert?.title ?? "", isPresented: alertShown, presenting: alert) { _ in
            Button("OK") {}
        } message: { shown in
            Text(shown.message)
        }
        .sensoryCue(sensory)
    }

    private func performFlow(_ action: ProjectFlowAction, in worktree: Worktree) {
        let id = worktree.id
        guard flowBusy.insert(id).inserted else { return }
        switch action {
        case .start:
            assert(worktree.flow.canStartNew, "the worktree must offer a new flow")
            sensory.fire(.impact(weight: .light))
        case .control(let control, _):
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
                        alert = .queued(flow.detail ?? "Flow queued until a running flow ends.")
                    }
                case .control(let control, let harness):
                    try await luned.controlFlow(
                        on: seat.machine, worktree: id, control: control, harness: harness)
                }
            } catch {
                fail(reason(error))
            }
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
    case control(FlowControl, Harness? = nil)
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
                            if control.supportsHarnessSwitch {
                                Menu(
                                    "\(control.title) with harness",
                                    systemImage: control.systemImage
                                ) {
                                    ForEach(Harness.choices, id: \.self) { harness in
                                        Button {
                                            performFlow(.control(control, harness))
                                        } label: {
                                            Label(
                                                harness.title, image: "harness-\(harness.program)")
                                        }
                                        .disabled(!flowEnabled)
                                    }
                                }
                                .disabled(!flowEnabled)
                            }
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
            VStack(alignment: .leading, spacing: 6) {
                AdaptiveRowHeader {
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        if mark?.isNews == true { NewDot() }
                        Text(view.title)
                            .fontWeight(waits ? .bold : .regular)
                            .foregroundStyle(waits ? Palette.accent : Palette.text)
                    }
                } trailing: {
                    if let lastPass = view.orchestrator?.lastPass {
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
