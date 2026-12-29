import Foundation
import LunePhone
import Observation

@Observable
final class ChatThread: Identifiable {
    private enum ActiveDelivery {
        case idle
        case sending(task: Task<Void, Never>, surface: UUID)
        case retrying(task: Task<Void, Never>)
    }

    private static let turnsMax = 100
    private static let transcriptBytesMax = 2 * 1024 * 1024

    let id = UUID()
    let machine: String
    let harness: Harness
    let outbox = Outbox()
    private let chat: LunePhone.Chat
    private(set) var trimmed = false
    private(set) var turns: [AskTurn] = []
    private var activeDelivery: ActiveDelivery = .idle

    init(machine: String, harness: Harness) {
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

    var canDiscard: Bool { !busy && outbox.typed.isEmpty }
    var unsent: Bool { turns.isEmpty && !busy }
    var empty: Bool { turns.isEmpty && canDiscard }

    func send(using luned: Luned, announcements: AnnouncementBus, surface: UUID) {
        guard access(in: luned).canSend else { return }
        send(announcements: announcements, surface: surface) { [self] words in
            try luned.send(words, to: chat, on: machine)
        }
    }

    func send(
        announcements: AnnouncementBus,
        surface: UUID,
        asking: @escaping (String) throws -> Asking
    ) {
        guard !busy, outbox.ready else { return }
        activeDelivery = .sending(
            task: Task {
                await deliver(announcements: announcements, asking: asking)
            },
            surface: surface
        )
    }

    func cancel(on surface: UUID? = nil) {
        switch activeDelivery {
        case .idle:
            return
        case .sending(let task, let current):
            if let surface, surface != current {
                activeDelivery = .sending(task: task, surface: surface)
            }
            task.cancel()
        case .retrying(let task):
            task.cancel()
        }
    }

    func retry(_ turn: AskTurn, using luned: Luned) {
        guard access(in: luned).canSend, let index = turns.restart(turn) else { return }
        activeDelivery = .retrying(
            task: Task { await redeliver(words: turn.words, into: index, using: luned) }
        )
    }

    private func access(in luned: Luned) -> ComposerAccess {
        ComposerAccess(
            busy: busy,
            reach: luned.machineReaches.first { $0.name == machine }
        )
    }

    private func deliver(
        announcements: AnnouncementBus,
        asking: (String) throws -> Asking
    ) async {
        precondition(busy, "deliver requires an active sending delivery")
        defer { activeDelivery = .idle }
        var accepted: Asking?
        let outcome = await outbox.send { [self] words in
            let turn = try asking(words)
            try await turn.arrivedUnlessCancelled()
            turns.append(AskTurn(words: words))
            accepted = turn
        }
        if outcome == .cancelled {
            if case .sending(_, let surface) = activeDelivery {
                announcements.post(.cancelled, on: surface)
            } else {
                assertionFailure("chat delivery must be in sending state")
            }
        }
        guard let accepted else { return }
        outbox.movedOn()
        precondition(!turns.isEmpty)
        await stream(accepted, into: turns.count - 1)
    }

    private func redeliver(words: String, into index: Int, using luned: Luned) async {
        precondition(busy, "redeliver requires an active retrying delivery")
        defer { activeDelivery = .idle }
        do {
            let turn = try luned.send(words, to: chat, on: machine)
            try await turn.arrivedUnlessCancelled()
            await stream(turn, into: index)
        } catch {
            turns[index].stopped = .current(error)
        }
    }

    private func stream(_ accepted: Asking, into index: Int) async {
        do {
            while let step = try await accepted.nextUnlessCancelled() {
                turns[index].steps.append(step)
            }
        } catch {
            turns[index].stopped = .current(error)
        }
        trimTranscript()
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
    static let recentMax = 24
    private(set) var current: ChatThread?
    private(set) var recent: [ChatThread] = []
    private(set) var parked: ChatThread?
    private(set) var lastHarness: Harness = .claudeCode
    var full = false

    mutating func reconcile(machines: [MachineReach]) {
        if machines.isEmpty {
            clearForEmptyMachines()
            return
        }
        if current == nil {
            if let thread = parked, machines.contains(where: { $0.name == thread.machine }) {
                parked = nil
                current = thread
                lastHarness = thread.harness
                return
            }
            flushParkedIfPossible()
            if let preferred = MachineReachability.defaultHost(in: machines) {
                pick(preferred, lastHarness)
            }
            return
        }
        flushParkedIfPossible()
        guard let active = current, !machines.contains(where: { $0.name == active.machine }) else {
            return
        }
        lastHarness = active.harness
        if let preferred = MachineReachability.defaultHost(in: machines) {
            pick(preferred, active.harness)
        }
    }

    private mutating func clearForEmptyMachines() {
        if let active = current {
            lastHarness = active.harness
            if !active.empty {
                archiveOrPark(active)
            }
            current = nil
        }
        full = false
        assert(current == nil)
    }

    mutating func pick(_ machine: String, _ harness: Harness, carryDraft: Bool = false) {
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
        let freshOnly = current?.turns.isEmpty == true
        if let parked,
            parked.machine == machine && parked.harness == harness && (!freshOnly || parked.unsent)
        {
            return parked
        }
        let existing = recent.first {
            $0.machine == machine && $0.harness == harness && (!freshOnly || $0.unsent)
        }
        return existing ?? ChatThread(machine: machine, harness: harness)
    }

    mutating func show(_ next: ChatThread) {
        guard current !== next else { return }
        recent.removeAll { $0 === next }
        if let current, !current.empty {
            guard insertIntoRecent(current) else {
                full = true
                return
            }
        }
        if parked === next {
            parked = nil
        }
        current = next
        lastHarness = next.harness
        flushParkedIfPossible()
        assert(recent.count <= Self.recentMax)
        assert(!recent.contains { $0 === next })
        assert(parked !== next)
    }

    mutating func discard(_ thread: ChatThread, on machine: String) {
        guard current === thread, !thread.busy else { return }
        current = ChatThread(machine: machine, harness: thread.harness)
        lastHarness = thread.harness
    }

    private mutating func insertIntoRecent(_ thread: ChatThread) -> Bool {
        if recent.count == Self.recentMax {
            guard let index = recent.lastIndex(where: { $0.canDiscard }) else {
                return false
            }
            recent.remove(at: index)
        }
        recent.insert(thread, at: 0)
        assert(recent.count <= Self.recentMax)
        return true
    }

    private mutating func archiveOrPark(_ thread: ChatThread) {
        precondition(!thread.empty)
        flushParkedIfPossible()
        if insertIntoRecent(thread) {
            return
        }
        parked = thread
    }

    private mutating func flushParkedIfPossible() {
        guard let thread = parked else { return }
        if thread.empty {
            parked = nil
        } else if insertIntoRecent(thread) {
            parked = nil
        }
    }
}
