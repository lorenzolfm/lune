import LunePhone
import SwiftUI

enum WorkUnavailableState: Equatable {
    case reaching
    case offline
    case removed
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
        if request.isRetrying && away == nil {
            return Spoken("Retrying issues and pull requests…", .low)
        }
        if !hasListing && request.isLoading {
            return Spoken("Loading issues and pull requests", .low)
        }
        return nil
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
                Button(action: refresh) {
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
                .touchTarget()
                .disabled(isRefreshing)
            }
        }
    }
}
