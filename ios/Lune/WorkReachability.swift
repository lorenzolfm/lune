import LunePhone
import SwiftUI

enum WorkUnavailableState: Equatable {
    case reaching
    case offline
    case removed
}

struct WorkLoadOutcome: Equatable {
    let request: WorkRequest
    let announcement: Spoken?
}

struct WorkReachability: Equatable {
    let reach: MachineReach?

    init(machine: String, in machines: [MachineReach]) {
        precondition(!machine.isEmpty, "machine name must not be empty")
        self.reach = machines.first { $0.name == machine }
    }

    init(reach: MachineReach?) {
        self.reach = reach
    }

    var isReached: Bool {
        reach?.isReached ?? false
    }

    var away: AwayMachine? {
        reach?.away
    }

    var unavailableState: WorkUnavailableState? {
        switch reach?.reached {
        case .reached: nil
        case .reaching: .reaching
        case .unreached: .offline
        case nil: .removed
        }
    }

    func placeholder(hasListing: Bool) -> WorkUnavailableState? {
        switch unavailableState {
        case .reaching: hasListing ? nil : .reaching
        case .offline: hasListing ? nil : .offline
        case .removed: .removed
        case nil: nil
        }
    }

    func visibleError(_ failure: String?) -> String? {
        guard away == nil else { return nil }
        return failure
    }

    func retryStatus(isLoading: Bool) -> RetryStatus {
        if isLoading { return .retrying }
        return isReached ? .ready : .blocked
    }

    func busyAnnouncement(
        for request: WorkRequest,
        hasListing: Bool,
        isRefreshingHost: Bool
    ) -> Spoken? {
        if isRefreshingHost { return Spoken("Refreshing connected machines…", .low) }
        guard isReached else { return nil }
        if request.isRetrying {
            return Spoken("Retrying issues and pull requests…", .low)
        }
        if request.isLoading, !hasListing {
            return Spoken("Loading issues and pull requests", .low)
        }
        return nil
    }

    func resolveLoadSuccess(from request: WorkRequest) -> WorkLoadOutcome {
        assert(request.isLoading, "load success must resolve an in-flight request")
        return WorkLoadOutcome(
            request: .settled,
            announcement: request.isRetrying ? Spoken("Loaded issues and pull requests") : nil
        )
    }

    func resolveLoadFailure(
        from request: WorkRequest,
        reason why: String,
        cancelled: Bool
    ) -> WorkLoadOutcome {
        assert(request.isLoading, "load failure must resolve an in-flight request")
        if cancelled {
            return WorkLoadOutcome(request: request.cancelled, announcement: nil)
        }
        guard isReached else {
            return WorkLoadOutcome(request: request.disconnected, announcement: nil)
        }
        return WorkLoadOutcome(request: .failed(why), announcement: Spoken.error(why))
    }

    func canTackle(selectedCount: Int) -> Bool {
        precondition(selectedCount >= 0, "selected count must be non-negative")
        return isReached && selectedCount > 0
    }
}

struct WorkUnavailableNotice: View {
    let machine: String
    let state: WorkUnavailableState
    let isRefreshing: Bool
    let refresh: () -> Void

    init(
        machine: String,
        state: WorkUnavailableState,
        isRefreshing: Bool = false,
        refresh: @escaping () -> Void
    ) {
        precondition(!machine.isEmpty, "machine name must not be empty")
        self.machine = machine
        self.state = state
        self.isRefreshing = isRefreshing
        self.refresh = refresh
    }

    var body: some View {
        ContentUnavailableView {
            switch state {
            case .reaching:
                Label("Connecting to \(machine)", systemImage: "arrow.clockwise")
            case .offline:
                Label("\(machine) is offline", systemImage: "wifi.exclamationmark")
            case .removed:
                Label(
                    "\(machine) is unavailable",
                    systemImage: "desktopcomputer.trianglebadge.exclamationmark"
                )
            }
        } description: {
            switch state {
            case .reaching:
                Text("Issues and pull requests will load once \(machine) connects.")
            case .offline:
                Text("Issues and pull requests will load when \(machine) reconnects.")
            case .removed:
                Text(
                    "The phone no longer shows \(machine). Refresh to check connected machines."
                )
            }
        } actions: {
            switch state {
            case .reaching, .offline:
                EmptyView()
            case .removed:
                TouchTargetButton(action: refresh) {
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
        }
    }
}

struct TackleBar: View {
    let selectedCount: Int
    let isEnabled: Bool
    let action: () -> Void

    init(selectedCount: Int, isEnabled: Bool, action: @escaping () -> Void) {
        precondition(selectedCount >= 0, "selected count must be non-negative")
        self.selectedCount = selectedCount
        self.isEnabled = isEnabled
        self.action = action
    }

    var body: some View {
        VStack(spacing: 0) {
            Palette.rule
                .frame(height: 1)
            Button(action: action) {
                Text(selectedCount > 0 ? "Tackle (\(selectedCount))" : "Tackle")
                    .font(.headline)
                    .frame(maxWidth: .infinity)
                    .touchTarget()
            }
            .prominentAction()
            .disabled(!isEnabled)
            .padding()
        }
        .background(Palette.surface)
    }
}
