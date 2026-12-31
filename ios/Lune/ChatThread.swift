import Foundation
import LunePhone
import Observation

struct QueuedPrompt: Identifiable, Equatable {
    let id: UUID
    let words: String

    init(id: UUID = UUID(), words: String) {
        self.id = id
        self.words = words
    }
}

@Observable
final class ChatThread: Identifiable {
    private enum ActiveDelivery {
        case idle
        case sending(id: UUID, task: Task<Void, Never>, surface: UUID)
        case retrying(id: UUID, task: Task<Void, Never>)
    }

    static let queueMax = 16
    private static let turnsMax = 100
    private static let transcriptBytesMax = 2 * 1024 * 1024

    let id = UUID()
    let machine: String
    let harness: Harness
    let outbox = Outbox()
    private let chat: LunePhone.Chat
    private(set) var trimmed = false
    private(set) var turns: [AskTurn] = []
    private(set) var queued: [QueuedPrompt] = []
    private var activeDelivery: ActiveDelivery = .idle

    init(machine: String, harness: Harness) {
        precondition(!machine.isEmpty, "machine must not be empty")
        self.machine = machine
        self.harness = harness
        self.chat = LunePhone.Chat(harness: harness)
    }

    var busy: Bool {
        if case .idle = activeDelivery { false } else { true }
    }

    var waiting: Bool { busy && !outbox.locked }

    var waitingAnnouncement: SettledSpoken? {
        waiting ? .waiting(for: harness.title) : nil
    }

    var canQueue: Bool { queued.count < Self.queueMax }
    var canDiscard: Bool { !busy && outbox.typed.isEmpty && queued.isEmpty }
    var unsent: Bool { turns.isEmpty && !busy }
    var empty: Bool { turns.isEmpty && canDiscard }

    func send(using luned: Luned, announcements: AnnouncementBus, surface: UUID) {
        let currentAccess = access(in: luned)
        if currentAccess.canQueue {
            _ = enqueue()
            return
        }
        guard currentAccess.canSend else { return }
        send(
            announcements: announcements,
            surface: surface,
            canDrain: { [self] in isReached(in: luned) }
        ) { [self] words in
            try luned.send(words, to: chat, on: machine)
        }
    }

    func send(
        announcements: AnnouncementBus,
        surface: UUID,
        canDrain: @escaping () -> Bool = { true },
        asking: @escaping (String) throws -> Asking
    ) {
        guard !busy, outbox.ready else { return }
        let deliveryID = UUID()
        activeDelivery = .sending(
            id: deliveryID,
            task: Task {
                await deliver(
                    id: deliveryID,
                    announcements: announcements,
                    canDrain: canDrain,
                    asking: asking
                )
            },
            surface: surface
        )
    }

    @discardableResult
    func enqueue() -> Bool {
        guard !outbox.locked, canQueue else { return false }
        let trimmed = outbox.typed.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return false }
        queued.append(QueuedPrompt(words: trimmed))
        outbox.typed = ""
        outbox.dismissFailure()
        assert(queued.count <= Self.queueMax)
        return true
    }

    @discardableResult
    func editQueued(_ id: QueuedPrompt.ID, replacingDraft: Bool = false) -> Bool {
        guard !outbox.locked, let index = queued.firstIndex(where: { $0.id == id }) else {
            return false
        }
        let words = queued[index].words
        let loaded = replacingDraft ? outbox.replaceDraft(words) : outbox.loadDraft(words)
        guard loaded else { return false }
        queued.remove(at: index)
        return true
    }

    @discardableResult
    func removeQueued(_ id: QueuedPrompt.ID) -> QueuedPrompt? {
        guard let index = queued.firstIndex(where: { $0.id == id }) else { return nil }
        return queued.remove(at: index)
    }

    func sendNow(
        _ id: QueuedPrompt.ID,
        using luned: Luned,
        announcements: AnnouncementBus,
        surface: UUID
    ) {
        guard isReached(in: luned) else { return }
        sendNow(
            id,
            announcements: announcements,
            surface: surface,
            canDrain: { [self] in isReached(in: luned) }
        ) { [self] words in
            try luned.send(words, to: chat, on: machine)
        }
    }

    func sendNow(
        _ id: QueuedPrompt.ID,
        announcements: AnnouncementBus,
        surface: UUID,
        canDrain: @escaping () -> Bool = { true },
        asking: @escaping (String) throws -> Asking
    ) {
        guard let item = removeQueued(id) else { return }
        let previousTask = activeTask
        previousTask?.cancel()
        let deliveryID = UUID()
        activeDelivery = .sending(
            id: deliveryID,
            task: Task {
                await previousTask?.value
                await deliverQueued(
                    words: item.words,
                    id: deliveryID,
                    canDrain: canDrain,
                    asking: asking
                )
            },
            surface: surface
        )
    }

    func cancel(on surface: UUID? = nil) {
        switch activeDelivery {
        case .idle:
            return
        case .sending(let id, let task, let current):
            if let surface, surface != current {
                activeDelivery = .sending(id: id, task: task, surface: surface)
            }
            task.cancel()
        case .retrying(_, let task):
            task.cancel()
        }
    }

    func retry(_ turn: AskTurn, using luned: Luned) {
        guard access(in: luned).canSend, let index = turns.restart(turn) else { return }
        let deliveryID = UUID()
        activeDelivery = .retrying(
            id: deliveryID,
            task: Task {
                await redeliver(id: deliveryID, words: turn.words, into: index, using: luned)
            }
        )
    }

    private var activeTask: Task<Void, Never>? {
        switch activeDelivery {
        case .idle: nil
        case .sending(_, let task, _), .retrying(_, let task): task
        }
    }

    private func isReached(in luned: Luned) -> Bool {
        luned.machineReaches.first { $0.name == machine }?.isReached == true
    }

    private func access(in luned: Luned) -> ComposerAccess {
        ComposerAccess(
            busy: busy,
            reach: luned.machineReaches.first { $0.name == machine },
            allowsQueue: true
        )
    }

    private func clearDelivery(id: UUID) {
        switch activeDelivery {
        case .idle:
            return
        case .sending(let current, _, _) where current == id:
            activeDelivery = .idle
        case .retrying(let current, _) where current == id:
            activeDelivery = .idle
        case .sending, .retrying:
            return
        }
    }

    private func deliver(
        id: UUID,
        announcements: AnnouncementBus,
        canDrain: () -> Bool,
        asking: (String) throws -> Asking
    ) async {
        precondition(busy, "deliver requires an active sending delivery")
        defer { clearDelivery(id: id) }
        var accepted: Asking?
        let outcome = await outbox.send { [self] words in
            let turn = try asking(words)
            try await turn.arrivedUnlessCancelled()
            turns.append(AskTurn(words: words))
            accepted = turn
        }
        if outcome == .cancelled {
            if case .sending(let current, _, let surface) = activeDelivery, current == id {
                announcements.post(.cancelled, on: surface)
            }
        }
        guard let accepted else { return }
        outbox.movedOn()
        precondition(!turns.isEmpty)
        let completed = await stream(accepted, into: turns.count - 1)
        if completed {
            await drainQueue(canDrain: canDrain, asking: asking)
        }
    }

    private func deliverQueued(
        words: String,
        id: UUID,
        canDrain: () -> Bool,
        asking: (String) throws -> Asking
    ) async {
        precondition(busy, "deliverQueued requires an active sending delivery")
        defer { clearDelivery(id: id) }
        let completed = await runQueuedTurn(words: words, asking: asking)
        if completed {
            await drainQueue(canDrain: canDrain, asking: asking)
        }
    }

    private func redeliver(id: UUID, words: String, into index: Int, using luned: Luned) async {
        precondition(busy, "redeliver requires an active retrying delivery")
        defer { clearDelivery(id: id) }
        do {
            let turn = try luned.send(words, to: chat, on: machine)
            try await turn.arrivedUnlessCancelled()
            let completed = await stream(turn, into: index)
            if completed {
                await drainQueue(
                    canDrain: { [self] in isReached(in: luned) },
                    asking: { [self] next in try luned.send(next, to: chat, on: machine) }
                )
            }
        } catch {
            turns[index].stopped = .current(error)
        }
    }

    private func drainQueue(
        canDrain: () -> Bool,
        asking: (String) throws -> Asking
    ) async {
        while !Task.isCancelled, canDrain(), !queued.isEmpty {
            let next = queued.removeFirst()
            let completed = await runQueuedTurn(words: next.words, asking: asking)
            if !completed {
                if Task.isCancelled && turns.last?.words != next.words {
                    queued.insert(next, at: 0)
                }
                return
            }
        }
    }

    private func runQueuedTurn(
        words: String,
        asking: (String) throws -> Asking
    ) async -> Bool {
        do {
            let turn = try asking(words)
            try await turn.arrivedUnlessCancelled()
            turns.append(AskTurn(words: words))
            return await stream(turn, into: turns.count - 1)
        } catch {
            if Task.isCancelled || error is CancellationError {
                return false
            }
            var failed = AskTurn(words: words)
            failed.stopped = .current(error)
            turns.append(failed)
            trimTranscript()
            return false
        }
    }

    private func stream(_ accepted: Asking, into index: Int) async -> Bool {
        var completed = false
        do {
            while let step = try await accepted.nextUnlessCancelled() {
                turns[index].steps.append(step)
            }
            completed = !Task.isCancelled
        } catch {
            turns[index].stopped = .current(error)
        }
        trimTranscript()
        return completed
    }

    private func trimTranscript() {
        precondition(!turns.isEmpty)
        var remaining = Self.transcriptBytesMax
        var keep = 0
        for turn in turns.suffix(Self.turnsMax).reversed() {
            remaining -= turn.words.utf8.count
            remaining -= turn.failed?.utf8.count ?? 0
            for step in turn.steps {
                if case .said(let text) = step {
                    remaining -= text.utf8.count
                }
            }
            if remaining < 0 && keep > 0 { break }
            keep += 1
        }
        if keep < turns.count {
            turns.removeFirst(turns.count - keep)
            trimmed = true
        }
        assert(!turns.isEmpty)
        assert(turns.count <= Self.turnsMax)
    }
}

struct ChatHistory {
    private enum ActiveSlot {
        case empty(parked: ChatThread?)
        case active(ChatThread)
    }

    static let recentMax = 24
    private var slot: ActiveSlot = .empty(parked: nil)
    private(set) var recent: [ChatThread] = []
    private(set) var lastHarness: Harness = .claudeCode
    var full = false

    var current: ChatThread? {
        if case .active(let thread) = slot { thread } else { nil }
    }

    var parked: ChatThread? {
        if case .empty(let thread) = slot { thread } else { nil }
    }

    mutating func reconcile(machines: [MachineReach]) {
        if machines.isEmpty {
            clearForEmptyMachines()
            assertReconcileInvariants(machines: machines)
            return
        }
        switch slot {
        case .empty(let parked):
            reconcileEmpty(parked: parked, machines: machines)
        case .active(let active):
            if !machines.contains(where: { $0.name == active.machine }) {
                lastHarness = active.harness
                if let preferred = MachineReachability.defaultHost(in: machines) {
                    pick(preferred, active.harness)
                }
            }
        }
        assertReconcileInvariants(machines: machines)
    }

    private mutating func reconcileEmpty(parked: ChatThread?, machines: [MachineReach]) {
        precondition(!machines.isEmpty, "machines must not be empty")
        if let thread = parked {
            if machines.contains(where: { $0.name == thread.machine }) {
                slot = .active(thread)
                lastHarness = thread.harness
                full = false
                return
            }
            if thread.empty || insertIntoRecent(thread) {
                slot = .empty(parked: nil)
                if let preferred = MachineReachability.defaultHost(in: machines) {
                    pick(preferred, lastHarness)
                }
                return
            }
            slot = .active(thread)
            lastHarness = thread.harness
            if let preferred = MachineReachability.defaultHost(in: machines) {
                pick(preferred, thread.harness)
            }
            return
        }
        if let preferred = MachineReachability.defaultHost(in: machines) {
            pick(preferred, lastHarness)
        }
    }

    private mutating func clearForEmptyMachines() {
        switch slot {
        case .active(let active):
            lastHarness = active.harness
            if active.empty || insertIntoRecent(active) {
                slot = .empty(parked: nil)
            } else {
                slot = .empty(parked: active)
            }
        case .empty(let parked):
            if let parked, parked.empty || insertIntoRecent(parked) {
                slot = .empty(parked: nil)
            }
        }
        full = false
        assert(current == nil)
        assert(!full)
        assertSlotInvariants()
    }

    mutating func pick(_ machine: String, _ harness: Harness, carryDraft: Bool = false) {
        precondition(!machine.isEmpty, "machine must not be empty")
        if current?.machine == machine && current?.harness == harness { return }
        let next = targetThread(for: machine, harness: harness)
        guard carryDraft, let source = current, !source.busy, next.outbox.typed.isEmpty,
            let draft = source.outbox.takeDraft()
        else {
            show(next)
            return
        }
        show(next)
        let holder = current === next ? next : source
        holder.outbox.typed = draft
    }

    private func targetThread(for machine: String, harness: Harness) -> ChatThread {
        precondition(!machine.isEmpty, "machine must not be empty")
        if let parked, parked.machine == machine && parked.harness == harness {
            return parked
        }
        let freshOnly = current?.turns.isEmpty == true
        let existing = recent.first {
            $0.machine == machine && $0.harness == harness && (!freshOnly || $0.unsent)
        }
        return existing ?? ChatThread(machine: machine, harness: harness)
    }

    mutating func show(_ next: ChatThread) {
        if case .active(let active) = slot, active === next { return }
        if case .empty(let parked?) = slot, parked === next {
            slot = .active(next)
            lastHarness = next.harness
            full = false
            assertSlotInvariants()
            return
        }
        let displaced = current ?? parked
        recent.removeAll { $0 === next }
        if let displaced, !displaced.empty {
            guard insertIntoRecent(displaced) else {
                full = true
                assert(recent.count == Self.recentMax)
                assert(!recent.contains { $0.canDiscard })
                assertSlotInvariants()
                return
            }
        }
        slot = .active(next)
        lastHarness = next.harness
        full = false
        assertSlotInvariants()
        assert(current === next)
        assert(!full)
    }

    mutating func discard(_ thread: ChatThread, on machine: String) {
        precondition(!machine.isEmpty, "machine must not be empty")
        guard case .active(let active) = slot, active === thread, !active.busy else { return }
        slot = .active(ChatThread(machine: machine, harness: active.harness))
        lastHarness = active.harness
        full = false
        assertSlotInvariants()
        assert(current?.machine == machine)
        assert(!full)
    }

    private mutating func insertIntoRecent(_ thread: ChatThread) -> Bool {
        precondition(!thread.empty, "only non-empty threads enter recent")
        precondition(recent.count <= Self.recentMax, "recent count must stay bounded")
        precondition(!recent.contains { $0 === thread }, "thread must not duplicate in recent")
        if recent.count == Self.recentMax {
            guard let index = recent.lastIndex(where: { $0.canDiscard }) else {
                return false
            }
            recent.remove(at: index)
        }
        recent.insert(thread, at: 0)
        assert(recent.count <= Self.recentMax)
        assert(recent.first === thread)
        return true
    }

    private func assertSlotInvariants() {
        assert(recent.count <= Self.recentMax)
        switch slot {
        case .active(let active):
            assert(!recent.contains { $0 === active })
        case .empty(let parked):
            if let parked {
                assert(!recent.contains { $0 === parked })
            }
        }
    }

    private func assertReconcileInvariants(machines: [MachineReach]) {
        assertSlotInvariants()
        if machines.isEmpty {
            assert(current == nil)
            assert(!full)
        } else {
            assert(current != nil)
            assert(parked == nil)
            if let active = current, !machines.contains(where: { $0.name == active.machine }) {
                assert(full)
            }
        }
    }
}
