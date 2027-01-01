import Foundation
import LunePhone
import Observation
import SwiftUI

protocol OvernightQueueFetching: Sendable {
    func overnightQueue(on machine: String) async throws -> OvernightQueue?
}

extension Spoken {
    static func retryingOvernightQueue(on machine: String) -> Spoken {
        Spoken("Retrying overnight queue on \(machine)…", .low)
    }

    static func loadedOvernightQueue(on machine: String) -> Spoken {
        Spoken("Loaded overnight queue on \(machine)")
    }
}

extension OvernightQueueFailure {
    var spoken: Spoken {
        precondition(!machine.isEmpty, "machine name must not be empty")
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

    private struct LoadError {
        let message: String
        let normalized: String
        var announced: Bool
    }

    private(set) var queues: [String: OvernightQueue] = [:]
    private var loadErrors: [String: LoadError] = [:]
    private(set) var loading: Set<String> = []
    private(set) var busyOrders: Set<OvernightOrderKey> = []
    private(set) var pruningMachines: Set<String> = []
    private var reloading: Set<String> = []
    private var changes: [String: Int] = [:]
    var isVisible = false
    @ObservationIgnored var surface: UUID?

    var errors: [String: String] { loadErrors.mapValues(\.message) }

    func entries(for machines: [Machine]) -> [OvernightQueueEntry] {
        machines.compactMap { machine in
            queues[machine.name].map { OvernightQueueEntry(machine: machine.name, queue: $0) }
        }.filter(\.hasContent)
    }

    func failures(for machines: [Machine]) -> [OvernightQueueFailure] {
        machines.filter(\.reached.isReached).compactMap { machine in
            loadErrors[machine.name].map {
                OvernightQueueFailure(machine: machine.name, message: $0.message)
            }
        }
    }

    func isLoading(for machines: [Machine]) -> Bool {
        machines.contains { $0.reached.isReached && loading.contains($0.name) }
    }

    func pruneRemoved(keeping machines: [String]) {
        let kept = Set(machines)
        queues = queues.filter { kept.contains($0.key) }
        loadErrors = loadErrors.filter { kept.contains($0.key) }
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
        await runLoad(
            on: machine, in: luned, announcements: announcements, trigger: .automatic)
    }

    @discardableResult
    func retry(
        on machine: String,
        reached: Bool,
        in luned: some OvernightQueueFetching,
        announcements: AnnouncementBus,
        onSensory: @escaping (SensoryFeedback) -> Void
    ) -> Task<Void, Never>? {
        guard
            OvernightQueueSection.retryStatus(
                reached: reached,
                loading: loading.contains(machine)
            ) == .ready
        else { return nil }
        let inserted = loading.insert(machine).inserted
        assert(inserted)
        onSensory(.impact(weight: .light))
        return Task {
            await runLoad(
                on: machine,
                in: luned,
                announcements: announcements,
                trigger: .retry(onSensory: onSensory)
            )
        }
    }

    @discardableResult
    func remove(
        _ order: OvernightOrder, on machine: String, in luned: Luned, feedback: FlowControlFeedback
    ) -> Task<Void, Never>? {
        guard order.canRemove else { return nil }
        guard feedback.confirmReached(machine, in: luned) else { return nil }
        let key = OvernightOrderKey(machine: machine, issueUrl: order.issueUrl)
        guard busyOrders.insert(key).inserted else { return nil }
        feedback.onSensory(.warning)
        return Task {
            defer {
                let removed = busyOrders.remove(key)
                assert(removed != nil, "the order must stay busy until removal finishes")
            }
            await apply(.remove(order), on: machine, in: luned, feedback: feedback)
        }
    }

    @discardableResult
    func prune(
        on machine: String, in luned: Luned, feedback: FlowControlFeedback
    ) -> Task<Void, Never>? {
        guard feedback.confirmReached(machine, in: luned) else { return nil }
        guard pruningMachines.insert(machine).inserted else { return nil }
        feedback.onSensory(.warning)
        return Task {
            defer {
                let removed = pruningMachines.remove(machine)
                assert(removed != nil, "the machine must stay busy until pruning finishes")
            }
            await apply(.clearNeedingYou, on: machine, in: luned, feedback: feedback)
        }
    }

    func reloadIfReached(
        on machine: String, in luned: Luned, announcements: AnnouncementBus
    ) async {
        guard luned.isMachineReached(machine) else { return }
        await load(on: machine, in: luned, announcements: announcements)
    }
}

extension OvernightQueueCoordinator {
    private enum LoadTrigger {
        case automatic
        case retry(onSensory: (SensoryFeedback) -> Void)

        var isRetry: Bool {
            switch self {
            case .automatic: false
            case .retry: true
            }
        }

        func fire(_ feedback: SensoryFeedback) {
            switch self {
            case .automatic: break
            case .retry(let onSensory): onSensory(feedback)
            }
        }
    }

    private enum LoadPassOutcome {
        case answered
        case superseded
        case cancelled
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

    private func runLoad(
        on machine: String,
        in luned: some OvernightQueueFetching,
        announcements: AnnouncementBus,
        trigger: LoadTrigger
    ) async {
        defer {
            loading.remove(machine)
            let reloadAsked = reloading.remove(machine) != nil
            if reloadAsked, Task.isCancelled {
                Task { await load(on: machine, in: luned, announcements: announcements) }
            }
        }
        var unanswered = trigger
        for _ in 0..<Self.reloadPassesMax {
            reloading.remove(machine)
            let outcome = await runLoadPass(
                on: machine, in: luned, announcements: announcements, trigger: unanswered)
            switch outcome {
            case .answered: unanswered = .automatic
            case .superseded: break
            case .cancelled: return
            }
            guard reloading.contains(machine) else { return }
        }
    }

    private func runLoadPass(
        on machine: String,
        in luned: some OvernightQueueFetching,
        announcements: AnnouncementBus,
        trigger: LoadTrigger
    ) async -> LoadPassOutcome {
        let version = changes[machine]
        let pendingBusy: PendingAnnouncement? =
            if trigger.isRetry, canAnnounce(in: announcements) {
                announcements.post(
                    .retryingOvernightQueue(on: machine),
                    settles: AnnouncementBus.busySettle,
                    on: surface
                )
            } else {
                nil
            }
        defer {
            if let pendingBusy {
                announcements.cancel(pendingBusy)
            }
        }
        do {
            let queue = try await luned.overnightQueue(on: machine)
            guard !Task.isCancelled else { return .cancelled }
            guard changes[machine] == version else { return .superseded }
            recordLoadSuccess(
                on: machine, queue: queue, announcements: announcements, trigger: trigger)
        } catch {
            guard !Task.isCancelled else { return .cancelled }
            guard changes[machine] == version else { return .superseded }
            recordLoadFailure(
                on: machine, reason: reason(error), announcements: announcements,
                trigger: trigger)
        }
        return .answered
    }

    private func recordLoadSuccess(
        on machine: String,
        queue: OvernightQueue?,
        announcements: AnnouncementBus,
        trigger: LoadTrigger
    ) {
        let hadLoadError = loadErrors.removeValue(forKey: machine) != nil
        if trigger.isRetry, hadLoadError, canAnnounce(in: announcements) {
            announcements.post(.loadedOvernightQueue(on: machine), on: surface)
        }
        if let queue {
            let previous = queues[machine]
            queues[machine] = queue
            announceChanges(
                on: machine, from: previous, to: queue, announcements: announcements)
        } else {
            queues.removeValue(forKey: machine)
        }
        trigger.fire(.success)
    }

    private func apply(
        _ mutation: Mutation, on machine: String, in luned: Luned, feedback: FlowControlFeedback
    ) async {
        let pending = feedback.announcements.post(
            mutation.busy(on: machine), settles: AnnouncementBus.busySettle)
        do {
            let queue = try await luned.changeOvernightQueue(on: machine, mutation.change)
            let previous = queues[machine]
            changes[machine, default: 0] += 1
            loadErrors.removeValue(forKey: machine)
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

    private func canAnnounce(in announcements: AnnouncementBus) -> Bool {
        isVisible && surface.map(announcements.isFrontmost) ?? true
    }

    private func announceChanges(
        on machine: String, from previous: OvernightQueue?, to current: OvernightQueue,
        announcements: AnnouncementBus
    ) {
        guard canAnnounce(in: announcements) else { return }
        let before = previous.map { OvernightQueueEntry(machine: machine, queue: $0) }
        let after = OvernightQueueEntry(machine: machine, queue: current)
        for spoken in after.spoken(since: before) {
            announcements.post(spoken)
        }
    }

    private func recordLoadFailure(
        on machine: String,
        reason message: String,
        announcements: AnnouncementBus,
        trigger: LoadTrigger
    ) {
        trigger.fire(.error)
        let normalized = message.trimmingCharacters(in: .whitespacesAndNewlines)
        let alreadyAnnounced =
            loadErrors[machine].map { $0.normalized == normalized && $0.announced } ?? false
        guard canAnnounce(in: announcements), trigger.isRetry || !alreadyAnnounced else {
            loadErrors[machine] = LoadError(
                message: message, normalized: normalized, announced: alreadyAnnounced)
            return
        }
        loadErrors[machine] = LoadError(
            message: message, normalized: normalized, announced: true)
        announcements.post(
            OvernightQueueFailure(machine: machine, message: message).spoken, on: surface)
    }
}
