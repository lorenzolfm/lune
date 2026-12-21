import LunePhone
import SwiftUI

struct ProjectView: View {
    let seat: ProjectSeat
    @Environment(Luned.self) private var luned
    @Environment(AnnouncementBus.self) private var announcements
    @State private var asking: AskPlace?
    @State private var startingAgent = false
    @State private var openedDestination: NewAgentDestination?
    @State private var tackling = false
    @State private var confirmation: DestructiveConfirmation?
    @State private var closings: Set<UInt64> = []
    @State private var flowCoordinator = FlowControlCoordinator()
    @State private var failed: ActionFailure?
    @State private var queuedFlow: String?
    @State private var heldStartWorktree: Worktree?
    @State private var heldStartReason = ""
    @State private var sensory = SensoryCue()

    var body: some View {
        let project = luned.project(at: seat)
        let machine = luned.model?.machines.first { $0.name == seat.machine }
        MoonList {
            if let machine {
                OfflineMachinesSection(machines: [machine])
            }
            if let project {
                if let why = project.holds.unlisted {
                    Section {
                        ErrorNotice(why, retry: { retryUnlisted(via: machine?.at.via) })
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
                            busy: worktreeBusy(for: worktree),
                            performFlow: { performFlow($0, in: worktree) },
                            close: { confirmClose(worktree) })
                    }
                }
            } else {
                Section {
                    let unavailable = copyText(key: .projectUnavailable)
                    ContentUnavailableView(
                        unavailable.summary,
                        systemImage: "folder.badge.questionmark",
                        description: Text(
                            "Lune can’t find this project on \(seat.machine). \(unavailable.hint)")
                    )
                }
            }
        }
        .refreshable { await luned.refresh() }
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
        .destructiveConfirmation($confirmation)
        .flowAbortConfirmation(
            flowCoordinator,
            feedback: flowFeedback(failureTitle: "Couldn’t update flow")
        )
        .alert(
            "Start held PR flow",
            isPresented: Binding(
                get: { heldStartWorktree != nil },
                set: {
                    if !$0 {
                        heldStartWorktree = nil
                        heldStartReason = ""
                    }
                }
            ),
            presenting: heldStartWorktree
        ) { worktree in
            TextField("Optional hold reason", text: $heldStartReason)
            Button("Start (auto)") {
                let reason = heldStartReason
                heldStartWorktree = nil
                heldStartReason = ""
                performFlow(
                    .start(interactive: false, holdBeforeLand: true, holdReason: reason),
                    in: worktree
                )
            }
            Button("Start (interactive)") {
                let reason = heldStartReason
                heldStartWorktree = nil
                heldStartReason = ""
                performFlow(
                    .start(interactive: true, holdBeforeLand: true, holdReason: reason),
                    in: worktree
                )
            }
            Button("Cancel", role: .cancel) {
                heldStartWorktree = nil
                heldStartReason = ""
            }
        } message: { worktree in
            Text("Start a PR flow on \(worktree.name) that pauses before landing.")
        }
        .actionFailureAlert($failed)
        .sensoryCue(sensory)
        .announceOfflineMachines(machine.map { [$0] } ?? [])
    }

    private func confirmClose(_ worktree: Worktree) {
        guard worktreeBusy(for: worktree) == nil else { return }
        confirmation = DestructiveConfirmation.closeWorktree(worktree.name) {
            close(worktree)
        }
    }

    private func close(_ worktree: Worktree) {
        let worktreeSeat = WorktreeSeat(machine: seat.machine, worktree: worktree.id)
        guard !flowCoordinator.isBusy(worktreeSeat), closings.insert(worktree.id).inserted else {
            return
        }
        let name = worktree.name
        sensory.fire(.warning)
        let pending = announcements.post(
            Spoken.closingWorktree(name), settles: AnnouncementBus.busySettle)
        Task {
            defer {
                let removed = closings.remove(worktree.id)
                assert(
                    removed != nil,
                    "the worktree must stay closing until the close request finishes")
            }
            do {
                try await luned.close(worktree, on: seat.machine)
                announcements.post(Spoken.closedWorktree(name))
                sensory.fire(.success)
            } catch {
                announcements.cancel(pending)
                fail("Couldn’t close worktree", detail: reason(error))
            }
        }
    }

    private func performFlow(_ action: ProjectFlowAction, in worktree: Worktree) {
        guard !closings.contains(worktree.id) else { return }
        switch action {
        case .start(let interactive, let holdBeforeLand, let holdReason):
            assert(worktree.flow.canStartNew, "the worktree must offer a new flow")
            let worktreeSeat = WorktreeSeat(machine: seat.machine, worktree: worktree.id)
            let name = worktree.name
            let trimmedReason = holdReason?.trimmingCharacters(in: .whitespacesAndNewlines)
            let normalizedReason = trimmedReason?.isEmpty == false ? trimmedReason : nil
            flowCoordinator.runBusy(
                on: worktreeSeat,
                sensory: .impact(weight: .light),
                busyAnnouncement: Spoken.startingFlow(worktree: name, interactive: interactive),
                feedback: flowFeedback(failureTitle: "Couldn’t start flow"),
                operation: {
                    let flow = try await luned.startFlow(
                        on: seat.machine, worktree: worktree.id, interactive: interactive,
                        holdBeforeLand: holdBeforeLand, holdReason: normalizedReason)
                    if case .queued = flow.state {
                        queuedFlow = flow.detail ?? "Flow queued until a running flow ends."
                        return nil
                    }
                    return Spoken.startedFlow(worktree: name, interactive: interactive)
                }
            )
        case .startHeld:
            heldStartReason = ""
            heldStartWorktree = worktree
        case .control(let control, let harness, let flow):
            let target = FlowControlTarget(seat: seat, worktree: worktree, flow: flow)
            flowCoordinator.request(
                control, harness: harness, on: target, in: luned,
                feedback: flowFeedback(failureTitle: "Couldn’t update flow")
            )
        case .editHold(let flow):
            let target = FlowControlTarget(seat: seat, worktree: worktree, flow: flow)
            flowCoordinator.beginHoldEdit(on: target)
        case .clearHold(let flow):
            let target = FlowControlTarget(seat: seat, worktree: worktree, flow: flow)
            flowCoordinator.clearHold(
                of: target, in: luned,
                feedback: flowFeedback(failureTitle: "Couldn’t update flow")
            )
        }
    }

    private func flowFeedback(failureTitle: String) -> FlowControlFeedback {
        FlowControlFeedback(
            announcements: announcements,
            onSensory: { sensory.fire($0) },
            onFailure: { failed = ActionFailure(failureTitle, detail: $0) }
        )
    }

    private func fail(_ title: String, detail: String) {
        failed = ActionFailure(title, detail: detail)
        sensory.fire(.error)
    }

    private func retryUnlisted(via host: String?) {
        if let host {
            luned.refresh(via: host)
        } else {
            Task { await luned.refresh() }
        }
    }

    private func worktreeBusy(for worktree: Worktree) -> WorktreeBusy? {
        let isClosing = closings.contains(worktree.id)
        let isFlowBusy = flowCoordinator.isBusy(
            WorktreeSeat(machine: seat.machine, worktree: worktree.id))
        assert(!(isClosing && isFlowBusy), "a worktree cannot close and update a flow at once")
        return Self.worktreeBusy(closing: isClosing, flowBusy: isFlowBusy)
    }

    static func worktreeBusy(closing: Bool, flowBusy: Bool) -> WorktreeBusy? {
        if closing {
            return .closing
        }
        if flowBusy {
            return .updatingFlow
        }
        return nil
    }

    private var queuedShown: Binding<Bool> {
        Binding(get: { queuedFlow != nil }, set: { if !$0 { queuedFlow = nil } })
    }
}

enum WorktreeBusy: Equatable {
    case closing
    case updatingFlow

    var label: String {
        switch self {
        case .closing: "Closing…"
        case .updatingFlow: "Updating…"
        }
    }
}

private enum ProjectFlowAction {
    case start(interactive: Bool, holdBeforeLand: Bool = false, holdReason: String? = nil)
    case startHeld
    case control(FlowControl, harness: Harness?, flow: Flow)
    case editHold(flow: Flow)
    case clearHold(flow: Flow)
}

private struct WorktreeHeader: View {
    let worktree: Worktree
    let ask: () -> Void
    let busy: WorktreeBusy?
    let performFlow: (ProjectFlowAction) -> Void
    let close: () -> Void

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
                if let flow = worktree.flow.active, let holdLine = flow.pendingLandHoldLine {
                    Label(holdLine, systemImage: "hand.raised")
                        .font(Palette.Typography.metadata)
                        .foregroundStyle(Palette.flow(.held(noticeDismissed: false)))
                        .textCase(nil)
                        .adaptiveLineLimit(2)
                }
                if let flow = worktree.flow.active, flow.showsDetail,
                    let detail = flow.displayDetail
                {
                    Text(detail)
                        .font(Palette.Typography.metadata)
                        .foregroundStyle(Palette.flow(flow.state))
                        .textCase(nil)
                        .adaptiveLineLimit(2)
                } else if let why = worktree.flow.unread {
                    Label(why, systemImage: "exclamationmark.triangle")
                        .font(Palette.Typography.metadata)
                        .foregroundStyle(Palette.mute)
                        .textCase(nil)
                        .adaptiveLineLimit(2)
                }
                if let waiting = worktree.flow.active?.awaitingIdleText {
                    InlineBusyLabel(waiting, announces: false)
                        .textCase(nil)
                }
            }
            Spacer()
            if let busy {
                InlineBusyLabel(busy.label, announces: false)
                    .textCase(nil)
            }
            Menu {
                if let flow = worktree.flow.active, flow.hasMenuActions {
                    Section("Flow") {
                        FlowControlButtons(
                            flow: flow,
                            disabled: busy != nil,
                            perform: { control, harness in
                                performFlow(.control(control, harness: harness, flow: flow))
                            },
                            onEditHold: {
                                performFlow(.editHold(flow: flow))
                            },
                            onClearHold: {
                                performFlow(.clearHold(flow: flow))
                            }
                        )
                    }
                }
                if worktree.flow.canStartNew {
                    Section("Flow") {
                        Button("Start PR flow (auto)", systemImage: "bolt") {
                            performFlow(.start(interactive: false))
                        }
                        .disabled(busy != nil)
                        Button("Start PR flow (interactive)", systemImage: "play.circle") {
                            performFlow(.start(interactive: true))
                        }
                        .disabled(busy != nil)
                        Button("Start PR flow (held)…", systemImage: "hand.raised") {
                            performFlow(.startHeld)
                        }
                        .disabled(busy != nil)
                    }
                }
                Button("Ask here", systemImage: "bubble.left", action: ask)
                    .disabled(busy == .closing)
                Button("Close worktree", systemImage: "xmark", role: .destructive, action: close)
                    .disabled(busy != nil)
            } label: {
                Image(systemName: "ellipsis.circle")
                    .accessibilityLabel("Worktree actions")
                    .touchTarget()
            }
        }
    }
}
