import Accessibility
import Foundation
import LunePhone
import SwiftUI

enum ProjectEmptyState: Equatable {
    case noWorktrees
    case noOpenWorktrees
    case missingFolder

    var title: String {
        switch self {
        case .noWorktrees: "No worktrees yet"
        case .noOpenWorktrees: "No open worktrees"
        case .missingFolder: "Project folder missing"
        }
    }

    var systemImage: String {
        switch self {
        case .noWorktrees, .noOpenWorktrees: "arrow.triangle.branch"
        case .missingFolder: "folder.badge.questionmark"
        }
    }

    var description: String {
        switch self {
        case .noWorktrees, .noOpenWorktrees:
            "Start a new agent or tackle open issues and pull requests."
        case .missingFolder: "The project folder is missing on this machine."
        }
    }

    var allowsStartActions: Bool {
        switch self {
        case .noWorktrees, .noOpenWorktrees: true
        case .missingFolder: false
        }
    }
}

enum WorktreeEmptyState: Equatable {
    case askOnly(canAsk: Bool)
    case askAndStartFlow(StartFlowState)

    enum StartFlowState: Equatable {
        case enabled
        case disabled(canAsk: Bool)

        var isEnabled: Bool {
            switch self {
            case .enabled: true
            case .disabled: false
            }
        }
    }

    init?(worktree: Worktree, reached: Bool, busy: WorktreeBusy?) {
        guard worktree.views.isEmpty else { return nil }
        let canAsk = busy != .closing
        if worktree.flow.canStartNew {
            if MachineReachability.canMutate(reached: reached, busy: busy != nil) {
                assert(canAsk, "a closing worktree cannot start a PR flow")
                self = .askAndStartFlow(.enabled)
            } else {
                self = .askAndStartFlow(.disabled(canAsk: canAsk))
            }
        } else {
            self = .askOnly(canAsk: canAsk)
        }
        assert(self.canAsk == canAsk, "empty worktree ask availability must match closing state")
        assert(
            (self.startFlow != nil) == worktree.flow.canStartNew,
            "empty worktree flow state must match flow startability")
    }

    var title: String {
        "No views listed"
    }

    var systemImage: String {
        "rectangle.on.rectangle.slash"
    }

    var description: String {
        switch self {
        case .askAndStartFlow:
            "Ask an agent in this worktree or start a PR flow."
        case .askOnly:
            "Ask an agent in this worktree."
        }
    }

    var canAsk: Bool {
        switch self {
        case .askOnly(let canAsk): canAsk
        case .askAndStartFlow(.enabled): true
        case .askAndStartFlow(.disabled(let canAsk)): canAsk
        }
    }

    var startFlow: StartFlowState? {
        switch self {
        case .askOnly: nil
        case .askAndStartFlow(let state): state
        }
    }
}

struct WorktreeEmptyStateView: View {
    let state: WorktreeEmptyState
    let ask: () -> Void
    let startFlow: (StartFlowChoice) -> Void

    var body: some View {
        ContentUnavailableView {
            Label(state.title, systemImage: state.systemImage)
        } description: {
            Text(state.description)
        } actions: {
            VStack(spacing: 8) {
                Button(action: ask) {
                    Label("Ask here", systemImage: "bubble.left")
                        .touchTarget()
                }
                .prominentAction()
                .disabled(!state.canAsk)
                if let startFlowState = state.startFlow {
                    Menu {
                        StartFlowMenuButtons(
                            isEnabled: startFlowState.isEnabled, start: startFlow)
                    } label: {
                        Label("Start PR flow", systemImage: "bolt")
                            .touchTarget()
                    }
                    .buttonStyle(.bordered)
                    .disabled(!startFlowState.isEnabled)
                }
            }
        }
    }
}

enum ProjectViewState: Equatable {
    case available(Project, machine: Machine)
    case listingFailed(why: String, machine: Machine)
    case away
    case unavailable(ProjectUnavailableNoticeContent)

    init(project: Project?, machine: Machine?, seat: ProjectSeat) {
        precondition(!seat.machine.isEmpty, "project seat machine must not be empty")
        guard let machine else {
            assert(project == nil, "a project requires its machine")
            self = .unavailable(.machineUnavailable(seat.machine))
            return
        }
        assert(machine.name == seat.machine, "the machine must match the project seat")
        if let project {
            assert(project.tag.id == seat.project, "the project must match the seat")
            self = .available(project, machine: machine)
            return
        }
        switch (machine.held, machine.reached.isReached) {
        case (.unkept(let why), _):
            self = .listingFailed(why: why, machine: machine)
        case (.untold, false), (.kept, false):
            self = .away
        case (.untold, true):
            self = .unavailable(.projectListUnavailable(machine: machine.name, via: machine.at.via))
        case (.kept, true):
            self = .unavailable(.projectUnavailable(machine: machine.name, via: machine.at.via))
        }
    }

    var statusAnnouncement: Spoken? {
        switch self {
        case .available(let project, _): project.holds.unlisted.map(Spoken.error)
        case .listingFailed(let why, _): Spoken.error(why)
        case .away: nil
        case .unavailable(let content): Spoken(content.title, .high)
        }
    }
}

enum ProjectUnavailableNoticeContent: Equatable {
    case projectListUnavailable(machine: String, via: String)
    case projectUnavailable(machine: String, via: String)
    case machineUnavailable(String)

    private static let missingProjectCopy = copyText(key: .projectUnavailable)

    var title: String {
        switch self {
        case .projectListUnavailable: "Project list unavailable"
        case .projectUnavailable: Self.missingProjectCopy.summary
        case .machineUnavailable(let machine): "\(machine) is unavailable"
        }
    }

    var systemImage: String {
        switch self {
        case .projectListUnavailable, .projectUnavailable: "folder.badge.questionmark"
        case .machineUnavailable: "desktopcomputer.trianglebadge.exclamationmark"
        }
    }

    var description: String {
        switch self {
        case .projectListUnavailable(let machine, _):
            "\(machine) didn’t send a project list."
        case .projectUnavailable(let machine, _):
            "Lune can’t find this project on \(machine). \(Self.missingProjectCopy.hint)"
        case .machineUnavailable(let machine):
            "The phone no longer shows \(machine). Refresh to check connected machines."
        }
    }

    enum RefreshTarget: Hashable {
        case host(via: String)
        case all
    }

    var refreshTarget: RefreshTarget {
        switch self {
        case .projectListUnavailable(_, let via), .projectUnavailable(_, let via): .host(via: via)
        case .machineUnavailable: .all
        }
    }
}

struct ProjectUnavailableNotice: View {
    let content: ProjectUnavailableNoticeContent
    @Environment(Luned.self) private var luned
    @State private var refreshAttempt: UUID?
    @State private var sensory = SensoryCue()

    var body: some View {
        ContentUnavailableView {
            Label(content.title, systemImage: content.systemImage)
        } description: {
            Text(content.description)
        } actions: {
            TouchTargetButton(action: startRefresh) {
                if refreshAttempt != nil {
                    HStack(spacing: 6) {
                        DecorativeSpinner(controlSize: .small)
                        Text("Refreshing…")
                            .foregroundStyle(Palette.mute)
                    }
                } else {
                    Text("Refresh")
                }
            }
            .disabled(refreshAttempt != nil)
        }
        .sensoryCue(sensory)
        .task(id: refreshAttempt) { [attempt = refreshAttempt] in
            guard let attempt, attempt == refreshAttempt else { return }
            defer {
                if refreshAttempt == attempt {
                    refreshAttempt = nil
                }
            }
            switch content.refreshTarget {
            case .host(let via):
                await luned.refreshHost(via: via)
            case .all:
                await luned.refresh()
            }
        }
        .onDisappear { refreshAttempt = nil }
    }

    private func startRefresh() {
        guard refreshAttempt == nil else { return }
        refreshAttempt = UUID()
        sensory.fire(.impact(weight: .light))
    }
}
