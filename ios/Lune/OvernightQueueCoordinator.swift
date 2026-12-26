import LunePhone
import Observation
import SwiftUI

protocol OvernightQueueFetching: Sendable {
    func overnightQueue(on machine: String) async throws -> OvernightQueue?
}

extension OvernightQueueFailure {
    var spoken: Spoken {
        let trimmed = message.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty {
            return Spoken.error("Couldn’t load overnight queue on \(machine)")
        }
        return Spoken.error("Couldn’t load overnight queue on \(machine): \(trimmed)")
    }
}

@Observable
final class OvernightQueueCoordinator {
    private static let reloadPassesMax = 4

    private(set) var queues: [String: OvernightQueue] = [:]
    private(set) var errors: [String: String] = [:]
    private(set) var loading: Set<String> = []
    private(set) var busyOrders: Set<OvernightOrderKey> = []
    private(set) var pruningMachines: Set<String> = []
    private var announcedErrors: [String: String] = [:]
    private var reloading: Set<String> = []
    private var changes: [String: Int] = [:]
    var isVisible = false

    func entries(for machines: [Machine]) -> [OvernightQueueEntry] {
        machines.compactMap { machine in
            queues[machine.name].map { OvernightQueueEntry(machine: machine.name, queue: $0) }
        }.filter(\.hasContent)
    }

    func failures(for machines: [Machine]) -> [OvernightQueueFailure] {
        machines.filter(\.reached.isReached).compactMap { machine in
            errors[machine.name].map { OvernightQueueFailure(machine: machine.name, message: $0) }
        }
    }

    func pruneRemoved(keeping machines: [String]) {
        let kept = Set(machines)
        queues = queues.filter { kept.contains($0.key) }
        errors = errors.filter { kept.contains($0.key) }
        announcedErrors = announcedErrors.filter { kept.contains($0.key) }
        changes = changes.filter { kept.contains($0.key) }
        reloading = reloading.intersection(kept)
    }

    func loadAll(
        on reached: [String], keeping known: [String], in luned: some OvernightQueueFetching,
        announcements: AnnouncementBus
    ) async {
        pruneRemoved(keeping: known)
        await withTaskGroup(of: Void.self) { group in
            for machine in reached {
                group.addTask {
                    await self.load(on: machine, in: luned, announcements: announcements)
                }
            }
        }
    }

    func load(
        on machine: String, in luned: some OvernightQueueFetching, announcements: AnnouncementBus
    ) async {
        guard loading.insert(machine).inserted else {
            reloading.insert(machine)
            return
        }
        defer {
            loading.remove(machine)
            let reloadAsked = reloading.remove(machine) != nil
            if reloadAsked, Task.isCancelled {
                Task { await load(on: machine, in: luned, announcements: announcements) }
            }
        }
        for _ in 0..<Self.reloadPassesMax {
            reloading.remove(machine)
            let version = changes[machine]
            do {
                let queue = try await luned.overnightQueue(on: machine)
                guard !Task.isCancelled else { return }
                if changes[machine] == version {
                    errors.removeValue(forKey: machine)
                    announcedErrors.removeValue(forKey: machine)
                    if let queue {
                        let previous = queues[machine]
                        queues[machine] = queue
                        announceChanges(
                            on: machine, from: previous, to: queue, announcements: announcements)
                    } else {
                        queues.removeValue(forKey: machine)
                    }
                }
            } catch {
                guard !Task.isCancelled else { return }
                if changes[machine] == version {
                    let message = reason(error)
                    errors[machine] = message
                    announceLoadFailure(on: machine, reason: message, announcements: announcements)
                }
            }
            guard reloading.contains(machine) else { return }
        }
    }

    private enum Mutation {
        case remove(OvernightOrder)
        case clearNeedingYou

        var change: OvernightChange {
            switch self {
            case .remove(let order): .remove(issueUrl: order.issueUrl)
            case .clearNeedingYou: .clearNeedingYou
            }
        }

        func busy(on machine: String) -> Spoken {
            switch self {
            case .remove(let order): Spoken.removingOvernightOrder(order)
            case .clearNeedingYou: Spoken.clearingOvernightOrders(on: machine)
            }
        }

        func completed(on machine: String) -> Spoken {
            switch self {
            case .remove(let order): Spoken.removedOvernightOrder(order)
            case .clearNeedingYou: Spoken.clearedOvernightOrders(on: machine)
            }
        }
    }

    func remove(
        _ order: OvernightOrder, on machine: String, in luned: Luned, feedback: FlowControlFeedback
    ) {
        guard order.canRemove else { return }
        guard feedback.confirmReached(machine, in: luned) else { return }
        let key = OvernightOrderKey(machine: machine, issueUrl: order.issueUrl)
        guard busyOrders.insert(key).inserted else { return }
        Task {
            defer { busyOrders.remove(key) }
            await apply(.remove(order), on: machine, in: luned, feedback: feedback)
        }
    }

    func prune(on machine: String, in luned: Luned, feedback: FlowControlFeedback) {
        guard feedback.confirmReached(machine, in: luned) else { return }
        guard pruningMachines.insert(machine).inserted else { return }
        Task {
            defer { pruningMachines.remove(machine) }
            await apply(.clearNeedingYou, on: machine, in: luned, feedback: feedback)
        }
    }

    func reloadIfReached(
        on machine: String, in luned: Luned, announcements: AnnouncementBus
    ) async {
        guard luned.isMachineReached(machine) else { return }
        await load(on: machine, in: luned, announcements: announcements)
    }

    private func apply(
        _ mutation: Mutation, on machine: String, in luned: Luned, feedback: FlowControlFeedback
    ) async {
        feedback.onSensory(.impact(weight: .light))
        let pending = feedback.announcements.post(
            mutation.busy(on: machine), settles: AnnouncementBus.busySettle)
        do {
            let queue = try await luned.changeOvernightQueue(on: machine, mutation.change)
            let previous = queues[machine]
            changes[machine, default: 0] += 1
            errors.removeValue(forKey: machine)
            announcedErrors.removeValue(forKey: machine)
            queues[machine] = queue
            feedback.announcements.post(mutation.completed(on: machine))
            announceChanges(
                on: machine, from: previous, to: queue, announcements: feedback.announcements)
            feedback.onSensory(.success)
        } catch {
            feedback.announcements.cancel(pending)
            changes[machine, default: 0] += 1
            feedback.onFailure(reason(error))
            feedback.onSensory(.error)
            await reloadIfReached(on: machine, in: luned, announcements: feedback.announcements)
        }
    }

    private func announceChanges(
        on machine: String, from previous: OvernightQueue?, to current: OvernightQueue,
        announcements: AnnouncementBus
    ) {
        guard isVisible else { return }
        let before = previous.map { OvernightQueueEntry(machine: machine, queue: $0) }
        let after = OvernightQueueEntry(machine: machine, queue: current)
        for spoken in after.spoken(since: before) {
            announcements.post(spoken)
        }
    }

    private func announceLoadFailure(
        on machine: String, reason message: String, announcements: AnnouncementBus
    ) {
        guard isVisible else { return }
        let normalized = message.trimmingCharacters(in: .whitespacesAndNewlines)
        guard announcedErrors[machine] != normalized else { return }
        announcedErrors[machine] = normalized
        announcements.post(OvernightQueueFailure(machine: machine, message: message).spoken)
    }
}
