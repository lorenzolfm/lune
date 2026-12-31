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
