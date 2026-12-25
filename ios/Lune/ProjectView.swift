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
    @State private var sensory = SensoryCue()
    @State private var retryingUnlisted = false
    @State private var retryTask: Task<Void, Never>?
    @State private var pendingRetry: PendingAnnouncement?

    var body: some View {
        let project = luned.project(at: seat)
        let machine = luned.model?.machines.first { $0.name == seat.machine }
        let reached = luned.isMachineReached(seat.machine)
        let hasCachedContent =
            project.map { $0.orchestrator != nil || !$0.holds.worktrees.isEmpty } ?? false
        MoonList {
            if let machine {
                OfflineMachinesSection(
                    machines: [machine],
                    staleFooter: MachineReachability.projectStaleFooter(
                        hasCachedContent: hasCachedContent)
                )
            }
            if let project {
                if let why = project.holds.unlisted {
                    Section {
                        ErrorNotice(
                            why,
                            retry: {
                                retryUnlisted(via: machine?.at.via, project: project.tag.name)
                            },
                            retryEnabled: MachineReachability.canRetryListing(
                                reached: machine?.reached, retrying: retryingUnlisted),
                            retrying: retryingUnlisted
                        )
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
                            reached: reached,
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
            feedback: flowFeedback(failureTitle: FlowControlFeedback.updateFailureTitle)
        )
        .modifier(
            StartHeldFlowAlert(worktree: $heldStartWorktree) { target, interactive, reason in
                performFlow(
                    .start(interactive: interactive, landHold: .manual(reason: reason)),
                    in: target
                )
            }
        )
        .actionFailureAlert($failed)
        .sensoryCue(sensory)
        .onDisappear(perform: cancelRetryUnlisted)
        .announceOfflineMachines(machine.map { [$0] } ?? [])
    }
}

extension ProjectView {
    private func confirmClose(_ worktree: Worktree) {
        guard worktreeBusy(for: worktree) == nil, luned.isMachineReached(seat.machine) else {
            return
        }
        confirmation = DestructiveConfirmation.closeWorktree(worktree.name) {
            close(worktree)
        }
    }

    private func close(_ worktree: Worktree) {
        if let blocked = luned.blockedReason(on: seat.machine) {
            fail("Couldn’t close worktree", detail: blocked)
            return
        }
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
        let feedback = flowFeedback(failureTitle: action.failureTitle)
        guard feedback.confirmReached(seat.machine, in: luned) else { return }
        switch action {
        case .start(let interactive, let landHold):
            assert(worktree.flow.canStartNew, "the worktree must offer a new flow")
            let worktreeSeat = WorktreeSeat(machine: seat.machine, worktree: worktree.id)
            let name = worktree.name
            flowCoordinator.runBusy(
                on: worktreeSeat,
                sensory: .impact(weight: .light),
                busyAnnouncement: Spoken.startingFlow(worktree: name, interactive: interactive),
                feedback: feedback,
                operation: {
                    let flow = try await luned.startFlow(
                        on: seat.machine, worktree: worktree.id, interactive: interactive,
                        landHold: landHold)
                    if case .queued = flow.state {
                        queuedFlow = flow.detail ?? "Flow queued until a running flow ends."
                        return nil
                    }
                    return Spoken.startedFlow(worktree: name, interactive: interactive)
                }
            )
        case .startHeld:
            heldStartWorktree = worktree
        case .control(let control, let harness, let flow):
            let target = FlowControlTarget(seat: seat, worktree: worktree, flow: flow)
            flowCoordinator.request(
                control, harness: harness, on: target, in: luned, feedback: feedback)
        case .editHold(let flow):
            let target = FlowControlTarget(seat: seat, worktree: worktree, flow: flow)
            flowCoordinator.beginHoldEdit(on: target)
        case .clearHold(let flow):
            let target = FlowControlTarget(seat: seat, worktree: worktree, flow: flow)
            flowCoordinator.clearHold(of: target, in: luned, feedback: feedback)
        case .moveFlow(let destination, let flow):
            let target = FlowControlTarget(seat: seat, worktree: worktree, flow: flow)
            flowCoordinator.moveFlow(target, to: destination, in: luned, feedback: feedback)
        case .clearStartAfter(let flow):
            let target = FlowControlTarget(seat: seat, worktree: worktree, flow: flow)
            flowCoordinator.clearStartAfter(of: target, in: luned, feedback: feedback)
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

    private func retryUnlisted(via host: String?, project: String) {
        let reached = luned.model?.machines.first { $0.name == seat.machine }?.reached
        guard MachineReachability.canRetryListing(reached: reached, retrying: retryingUnlisted)
        else { return }
        retryingUnlisted = true
        sensory.fire(.impact(weight: .light))
        let pending = announcements.post(
            Spoken.retryingWorktrees(in: project), settles: AnnouncementBus.busySettle)
        pendingRetry = pending
        retryTask = Task {
            defer {
                announcements.cancel(pending)
                if pendingRetry == pending {
                    pendingRetry = nil
                    retryingUnlisted = false
                    retryTask = nil
                }
            }
            if let host {
                await luned.refreshHost(via: host)
            } else {
                await luned.refresh()
            }
        }
    }

    private func cancelRetryUnlisted() {
        retryTask?.cancel()
        retryTask = nil
        if let pending = pendingRetry {
            announcements.cancel(pending)
            pendingRetry = nil
        }
        retryingUnlisted = false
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
