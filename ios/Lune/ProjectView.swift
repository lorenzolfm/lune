import LunePhone
import SwiftUI

struct Tackling: Identifiable {
    let project: Project

    var id: UInt64 { project.tag.id }
}

struct ProjectView: View {
    let seat: ProjectSeat
    @Environment(Luned.self) private var luned
    @Environment(AnnouncementBus.self) private var announcements
    @State private var asking: AskPlace?
    @State private var startingAgent = false
    @State private var openedDestination: NewAgentDestination?
    @State private var tackling: Tackling?
    @State private var confirmation: DestructiveConfirmation?
    @State private var closings: Set<UInt64> = []
    @State private var flowCoordinator = FlowControlCoordinator()
    @State private var failed: ActionFailure?
    @State private var queuedFlow: String?
    @State private var heldStart: HeldStart?
    @State private var sensory = SensoryCue()
    @State private var surface = UUID()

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
                if let machine, let why = project.holds.unlisted {
                    Section {
                        ListingRetryNotice(
                            why: why, machine: machine, kind: .worktrees(project.tag))
                    }
                }
                if let emptyState = Self.emptyState(for: project, reached: reached) {
                    Section {
                        ContentUnavailableView {
                            Label(emptyState.title, systemImage: emptyState.systemImage)
                        } description: {
                            Text(emptyState.description)
                        } actions: {
                            if emptyState.allowsStartActions {
                                VStack(spacing: 8) {
                                    Button {
                                        startingAgent = true
                                    } label: {
                                        Label("New agent", systemImage: "sparkles")
                                            .touchTarget()
                                    }
                                    .prominentAction()
                                    Button {
                                        tackling = Tackling(project: project)
                                    } label: {
                                        Label("Tackle issues and pulls", systemImage: "checklist")
                                            .touchTarget()
                                    }
                                    .buttonStyle(.bordered)
                                }
                            }
                        }
                    }
                }
                if let orchestrator = project.orchestrator {
                    Section {
                        ViewRow(view: orchestrator.view, failed: $failed)
                    }
                }
                ForEach(project.holds.worktrees, id: \.id) { worktree in
                    let busy = worktreeBusy(for: worktree)
                    Section {
                        ForEach(worktree.views, id: \.id) { view in
                            ViewRow(view: view, failed: $failed)
                        }
                        if let emptyState = WorktreeEmptyState(
                            worktree: worktree, reached: reached, busy: busy)
                        {
                            WorktreeEmptyStateView(
                                state: emptyState,
                                ask: { ask(in: worktree) },
                                startFlow: { performFlow($0.action, in: worktree) })
                        }
                    } header: {
                        WorktreeHeader(
                            worktree: worktree,
                            ask: { ask(in: worktree) },
                            busy: busy,
                            reached: reached,
                            performFlow: { performFlow($0, in: worktree) },
                            close: { confirmClose(worktree) })
                    }
                }
            } else {
                unavailableSection(machine: machine)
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
            if let project, Self.allowsStartMenu(for: project) {
                Menu("Start", systemImage: "plus") {
                    Button("New agent", systemImage: "sparkles") { startingAgent = true }
                    Button("Tackle issues and pulls", systemImage: "checklist") {
                        tackling = Tackling(project: project)
                    }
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
        .sheet(item: $tackling) { opened in
            NavigationStack { WorkView(machine: seat.machine, project: opened.project) }
        }
        .destructiveConfirmation($confirmation)
        .flowAbortConfirmation(
            flowCoordinator,
            feedback: flowFeedback(failureTitle: FlowControlFeedback.updateFailureTitle)
        )
        .sheet(item: $heldStart) { held in
            HeldStartSheet(
                machine: seat.machine,
                worktree: held.worktree,
                start: { interactive, landHold in
                    if startFlow(interactive: interactive, landHold: landHold, in: held.worktree) {
                        heldStart = nil
                    }
                },
                onCancel: { heldStart = nil }
            )
        }
        .dismissOnPushRoute {
            asking = nil
            startingAgent = false
            tackling = nil
            heldStart = nil
            queuedFlow = nil
        }
        .actionFailureAlert($failed)
        .sensoryCue(sensory)
        .announce(Self.statusAnnouncement(for: project, machine: machine), surface: surface)
        .announceOfflineMachines(machine.map { [$0] } ?? [], surface: surface)
    }
}

extension ProjectView {
    @ViewBuilder
    private func unavailableSection(machine: Machine?) -> some View {
        let state = ProjectUnavailableState.resolve(machine: machine)
        switch state {
        case .listingFailed(let why):
            if let machine {
                Section {
                    ListingRetryNotice(why: why, machine: machine, kind: .projects)
                }
            }
        case .offline:
            EmptyView()
        case .projectListUnavailable, .projectUnavailable, .machineUnavailable:
            if let content = state.noticeContent(machineName: seat.machine),
                let target = state.refreshTarget(machine: machine)
            {
                Section {
                    ProjectUnavailableNotice(content: content, target: target)
                }
            }
        }
    }

    private func ask(in worktree: Worktree) {
        assert(!seat.machine.isEmpty, "project seat machine must not be empty")
        assert(!worktree.folder.isEmpty, "worktree folder must not be empty")
        guard worktreeBusy(for: worktree) != .closing else { return }
        asking = AskPlace(
            machine: seat.machine, target: .folder(worktree.folder), title: worktree.name)
    }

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

    private func startFlow(interactive: Bool, landHold: LandHold, in worktree: Worktree) -> Bool {
        let worktreeSeat = WorktreeSeat(machine: seat.machine, worktree: worktree.id)
        guard !closings.contains(worktree.id), !flowCoordinator.isBusy(worktreeSeat) else {
            return false
        }
        let feedback = flowFeedback(failureTitle: ProjectFlowAction.startHeld.failureTitle)
        guard feedback.confirmReached(seat.machine, in: luned) else { return false }
        dispatchStartFlow(
            interactive: interactive, landHold: landHold, in: worktree,
            worktreeSeat: worktreeSeat, feedback: feedback)
        return true
    }

    private func dispatchStartFlow(
        interactive: Bool, landHold: LandHold, in worktree: Worktree,
        worktreeSeat: WorktreeSeat, feedback: FlowControlFeedback
    ) {
        assert(worktree.flow.canStartNew, "the worktree must offer a new flow")
        let name = worktree.name
        flowCoordinator.runBusy(
            on: worktreeSeat, sensory: .impact(weight: .light),
            busyAnnouncement: Spoken.startingFlow(worktree: name, interactive: interactive),
            feedback: feedback
        ) {
            let flow = try await luned.startFlow(
                on: seat.machine, worktree: worktree.id, interactive: interactive,
                landHold: landHold)
            if case .queued = flow.state {
                queuedFlow = flow.detail ?? "Flow queued until a running flow ends."
                return nil
            }
            return Spoken.startedFlow(worktree: name, interactive: interactive)
        }
        assert(flowCoordinator.isBusy(worktreeSeat), "startFlow must mark the worktree seat busy")
    }

    private func performFlow(_ action: ProjectFlowAction, in worktree: Worktree) {
        let worktreeSeat = WorktreeSeat(machine: seat.machine, worktree: worktree.id)
        guard !closings.contains(worktree.id), !flowCoordinator.isBusy(worktreeSeat) else { return }
        let feedback = flowFeedback(failureTitle: action.failureTitle)
        guard feedback.confirmReached(seat.machine, in: luned) else { return }
        let target = { FlowControlTarget(seat: seat, worktree: worktree, flow: $0) }
        switch action {
        case .start(let interactive, let landHold):
            dispatchStartFlow(
                interactive: interactive, landHold: landHold, in: worktree,
                worktreeSeat: worktreeSeat, feedback: feedback)
        case .startHeld:
            guard worktree.flow.canStartNew else { return }
            heldStart = HeldStart(worktree: worktree)
        case .control(let control, let harness, let flow):
            flowCoordinator.request(
                control, harness: harness, on: target(flow), in: luned, feedback: feedback)
        case .editHold(let flow):
            flowCoordinator.beginHoldEdit(on: target(flow))
        case .clearHold(let flow):
            flowCoordinator.clearHold(of: target(flow), in: luned, feedback: feedback)
        case .moveFlow(let destination, let flow):
            flowCoordinator.moveFlow(target(flow), to: destination, in: luned, feedback: feedback)
        case .clearStartAfter(let flow):
            flowCoordinator.clearStartAfter(of: target(flow), in: luned, feedback: feedback)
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

    private func worktreeBusy(for worktree: Worktree) -> WorktreeBusy? {
        let isClosing = closings.contains(worktree.id)
        let isFlowBusy = flowCoordinator.isBusy(
            WorktreeSeat(machine: seat.machine, worktree: worktree.id))
        assert(!(isClosing && isFlowBusy), "a worktree cannot close and update a flow at once")
        return Self.worktreeBusy(closing: isClosing, flowBusy: isFlowBusy)
    }

    static func allowsStartMenu(for project: Project) -> Bool {
        !project.missing
    }

    static func statusAnnouncement(for project: Project?, machine: Machine?) -> Spoken? {
        if let project {
            return project.holds.unlisted.map(Spoken.error)
        }
        return ProjectUnavailableState.resolve(machine: machine).statusAnnouncement
    }

    static func emptyState(for project: Project, reached: Bool) -> ProjectEmptyState? {
        guard reached, project.orchestrator == nil else {
            return nil
        }
        let state: ProjectEmptyState
        switch project.holds {
        case .folder, .untold, .clone(_, .unlisted):
            return nil
        case .clone(let worktrees, .listed(let subfolders)):
            guard worktrees.isEmpty else {
                return nil
            }
            if project.missing {
                state = .missingFolder
            } else {
                state = subfolders.isEmpty ? .noWorktrees : .noOpenWorktrees
            }
        case .clone(let worktrees, .untold):
            guard worktrees.isEmpty else {
                return nil
            }
            state = project.missing ? .missingFolder : .noWorktrees
        }
        assert(
            project.holds.unlisted == nil,
            "empty state must not coexist with an unlisted worktree notice")
        assert(
            project.holds.worktrees.isEmpty,
            "empty state must not render when worktrees are present")
        assert(
            state.allowsStartActions == Self.allowsStartMenu(for: project),
            "empty state and toolbar start actions must agree")
        return state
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
