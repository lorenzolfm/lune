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

struct ProjectUnavailableNoticeContent: Equatable {
    let title: String
    let systemImage: String
    let description: String
}

enum ProjectUnavailableRefreshTarget: Equatable {
    case host(via: String)
    case all
}

enum ProjectUnavailableState: Equatable {
    case listingFailed(String)
    case offline
    case projectListUnavailable
    case projectUnavailable
    case machineUnavailable

    static func resolve(machine: Machine?) -> ProjectUnavailableState {
        guard let machine else {
            return .machineUnavailable
        }
        switch machine.held {
        case .unkept(let why):
            return .listingFailed(why)
        case .untold:
            return machine.reached.isReached ? .projectListUnavailable : .offline
        case .kept:
            return machine.reached.isReached ? .projectUnavailable : .offline
        }
    }

    func noticeContent(machineName: String) -> ProjectUnavailableNoticeContent? {
        precondition(!machineName.isEmpty, "machine name must not be empty")
        switch self {
        case .listingFailed, .offline:
            return nil
        case .projectListUnavailable:
            return ProjectUnavailableNoticeContent(
                title: "Project list unavailable",
                systemImage: "folder.badge.questionmark",
                description: "\(machineName) didn’t send a project list."
            )
        case .projectUnavailable:
            let unavailable = copyText(key: .projectUnavailable)
            return ProjectUnavailableNoticeContent(
                title: unavailable.summary,
                systemImage: "folder.badge.questionmark",
                description: "Lune can’t find this project on \(machineName). \(unavailable.hint)"
            )
        case .machineUnavailable:
            return ProjectUnavailableNoticeContent(
                title: "\(machineName) is unavailable",
                systemImage: "desktopcomputer.trianglebadge.exclamationmark",
                description:
                    "The phone no longer shows \(machineName). Refresh to check connected machines."
            )
        }
    }

    func refreshTarget(machine: Machine?) -> ProjectUnavailableRefreshTarget? {
        switch self {
        case .listingFailed, .offline:
            return nil
        case .projectListUnavailable, .projectUnavailable:
            guard let machine else { return nil }
            return .host(via: machine.at.via)
        case .machineUnavailable:
            return .all
        }
    }

    var statusAnnouncement: Spoken? {
        switch self {
        case .listingFailed(let why):
            Spoken.error(why)
        case .offline:
            nil
        case .projectListUnavailable:
            Spoken("Project list unavailable", .high)
        case .projectUnavailable, .machineUnavailable:
            Spoken(copyText(key: .projectUnavailable).summary, .high)
        }
    }
}

private struct ProjectUnavailableRefreshAttempt: Equatable {
    let id: UUID
    let target: ProjectUnavailableRefreshTarget
}

struct ProjectUnavailableNotice: View {
    let content: ProjectUnavailableNoticeContent
    let target: ProjectUnavailableRefreshTarget
    @Environment(Luned.self) private var luned
    @State private var isRefreshing = false
    @State private var refreshAttempt: ProjectUnavailableRefreshAttempt?
    @State private var sensory = SensoryCue()

    var body: some View {
        ContentUnavailableView {
            Label(content.title, systemImage: content.systemImage)
        } description: {
            Text(content.description)
        } actions: {
            TouchTargetButton(action: startRefresh) {
                if isRefreshing {
                    HStack(spacing: 6) {
                        DecorativeSpinner(controlSize: .small)
                        Text("Refreshing…")
                            .foregroundStyle(Palette.mute)
                    }
                } else {
                    Text("Refresh")
                }
            }
            .disabled(isRefreshing)
        }
        .sensoryCue(sensory)
        .task(id: refreshAttempt) {
            guard let attempt = refreshAttempt, isRefreshing else { return }
            defer {
                if refreshAttempt == attempt {
                    isRefreshing = false
                }
            }
            switch attempt.target {
            case .host(let via):
                _ = await luned.refreshHost(via: via)
            case .all:
                await luned.refresh()
            }
        }
    }

    private func startRefresh() {
        guard !isRefreshing else { return }
        isRefreshing = true
        refreshAttempt = ProjectUnavailableRefreshAttempt(id: UUID(), target: target)
        sensory.fire(.impact(weight: .light))
    }
}
