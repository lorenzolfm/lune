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

enum ListingRetryTarget: Equatable {
    case projects(machine: String)
    case worktrees(ProjectSeat)
}

enum ListingRetryOutcome {
    static func resolve(
        in model: Model?,
        target: ListingRetryTarget,
        previousError: String,
        cancelled: Bool
    ) -> Spoken? {
        switch target {
        case .projects(let machine):
            return resolveProjects(in: model, machine: machine, cancelled: cancelled)
        case .worktrees(let seat):
            return resolveWorktrees(
                in: model, seat: seat, previousError: previousError, cancelled: cancelled)
        }
    }

    private static func resolveProjects(
        in model: Model?,
        machine: String,
        cancelled: Bool
    ) -> Spoken? {
        guard let updated = model?.machines.first(where: { $0.name == machine }) else {
            return nil
        }
        switch updated.held {
        case .kept:
            return .loadedProjects(on: machine)
        case .unkept(let remaining):
            return cancelled ? nil : .error(remaining)
        case .untold:
            return nil
        }
    }

    private static func resolveWorktrees(
        in model: Model?,
        seat: ProjectSeat,
        previousError: String,
        cancelled: Bool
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
        guard !cancelled, remaining == previousError else {
            return nil
        }
        return .error(remaining)
    }
}

struct ListingRetryNotice: View {
    let why: String
    let machine: Machine
    let spoken: Spoken
    let projectSeat: ProjectSeat?
    @Environment(Luned.self) private var luned
    @Environment(AnnouncementBus.self) private var announcements
    @State private var retrying = false
    @State private var sensory = SensoryCue()

    init(
        why: String,
        machine: Machine,
        spoken: Spoken,
        projectSeat: ProjectSeat? = nil
    ) {
        self.why = why
        self.machine = machine
        self.spoken = spoken
        self.projectSeat = projectSeat
    }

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
            let previousError = why
            let target =
                projectSeat.map(ListingRetryTarget.worktrees)
                ?? .projects(machine: machine.name)
            let pending = announcements.post(spoken, settles: AnnouncementBus.busySettle)
            await luned.refreshHost(via: machine.at.via)
            announcements.cancel(pending)
            if let outcome = ListingRetryOutcome.resolve(
                in: luned.model,
                target: target,
                previousError: previousError,
                cancelled: Task.isCancelled
            ) {
                announcements.post(outcome)
            }
            retrying = false
        }
    }
}
