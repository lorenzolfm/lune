import LunePhone
import SwiftUI

extension MachineReachability {
    static func listingRetry(
        reached: Reached, directReach: Reached?, retrying: Bool
    ) -> RetryStatus {
        if retrying { return .retrying }
        switch reached {
        case .reached: return .ready
        case .reaching: return .blocked
        case .unreached:
            return canReconnect(reached, directReach: directReach) ? .ready : .blocked
        }
    }
}

extension Spoken {
    static func loadedProjects(on machine: String) -> Spoken {
        Spoken("Loaded project list on \(machine)")
    }

    static func loadedWorktrees(in project: String) -> Spoken {
        Spoken("Loaded worktrees in \(project)")
    }
}

enum ListingRetryKind: Equatable {
    case projects
    case worktrees(ProjectTag)

    func spoken(on machine: String) -> Spoken {
        precondition(!machine.isEmpty, "machine name must not be empty")
        switch self {
        case .projects:
            return .retryingProjects(on: machine)
        case .worktrees(let project):
            return .retryingWorktrees(in: project.name)
        }
    }

    func target(on machine: String, previousError: String) -> ListingRetryTarget {
        precondition(!machine.isEmpty, "machine name must not be empty")
        switch self {
        case .projects:
            return .projects(machine: machine, previousError: previousError)
        case .worktrees(let project):
            return .worktrees(
                ProjectSeat(machine: machine, project: project.id),
                previousError: previousError)
        }
    }
}

enum ListingRetryTarget: Equatable {
    case projects(machine: String, previousError: String)
    case worktrees(ProjectSeat, previousError: String)
}

enum ListingRetryOutcome {
    static func resolve(
        in model: Model?,
        target: ListingRetryTarget,
        refresh: HostRefreshOutcome
    ) -> Spoken? {
        switch target {
        case .projects(let machine, let previousError):
            precondition(!machine.isEmpty, "machine name must not be empty")
            return resolveProjects(
                in: model, machine: machine, previousError: previousError, refresh: refresh)
        case .worktrees(let seat, let previousError):
            precondition(!seat.machine.isEmpty, "machine name must not be empty")
            return resolveWorktrees(
                in: model, seat: seat, previousError: previousError, refresh: refresh)
        }
    }

    private static func resolveProjects(
        in model: Model?,
        machine: String,
        previousError: String,
        refresh: HostRefreshOutcome
    ) -> Spoken? {
        guard let updated = model?.machines.first(where: { $0.name == machine }) else {
            return nil
        }
        switch updated.held {
        case .kept:
            return .loadedProjects(on: machine)
        case .unkept(let remaining):
            guard refresh == .settled, updated.reached.isReached, remaining == previousError else {
                return nil
            }
            return .error(remaining)
        case .untold:
            return nil
        }
    }

    private static func resolveWorktrees(
        in model: Model?,
        seat: ProjectSeat,
        previousError: String,
        refresh: HostRefreshOutcome
    ) -> Spoken? {
        guard let updated = model?.machines.first(where: { $0.name == seat.machine }),
            case .kept(let projects) = updated.held,
            let project = projects.first(where: { $0.tag.id == seat.project })
        else {
            return nil
        }
        guard let remaining = project.holds.unlisted else {
            return .loadedWorktrees(in: project.tag.name)
        }
        guard refresh == .settled, updated.reached.isReached, remaining == previousError else {
            return nil
        }
        return .error(remaining)
    }
}

struct ListingRetryNotice: View {
    let why: String
    let machine: Machine
    let kind: ListingRetryKind
    @Environment(Luned.self) private var luned
    @Environment(AnnouncementBus.self) private var announcements
    @State private var retrying = false
    @State private var sensory = SensoryCue()

    var body: some View {
        ErrorNotice(
            why,
            retry: {
                retrying = true
                sensory.fire(.impact(weight: .light))
            },
            retryStatus: MachineReachability.listingRetry(
                reached: machine.reached,
                directReach: luned.directReach(via: machine.at.via),
                retrying: retrying)
        )
        .sensoryCue(sensory)
        .task(id: retrying) {
            guard retrying else { return }
            let target = kind.target(on: machine.name, previousError: why)
            let pending = announcements.post(
                kind.spoken(on: machine.name), settles: AnnouncementBus.busySettle)
            let refresh = await luned.refreshHost(via: machine.at.via)
            announcements.cancel(pending)
            if let outcome = ListingRetryOutcome.resolve(
                in: luned.model,
                target: target,
                refresh: refresh
            ) {
                announcements.post(outcome)
            }
            retrying = false
        }
    }
}
