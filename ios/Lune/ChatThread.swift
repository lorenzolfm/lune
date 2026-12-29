import Foundation
import LunePhone
import Observation

@Observable
final class ChatThread: Identifiable {
    private static let turnsMax = 100
    private static let transcriptBytesMax = 2 * 1024 * 1024

    let id = UUID()
    let machine: String
    let harness: Harness
    let outbox = Outbox()
    private let chat: LunePhone.Chat
    private(set) var trimmed = false
    private(set) var turns: [AskTurn] = []
    private(set) var busy = false
    @ObservationIgnored private var delivery: Task<Void, Never>?

    init(machine: String, harness: Harness) {
        self.machine = machine
        self.harness = harness
        self.chat = LunePhone.Chat(harness: harness)
    }

    var canDiscard: Bool { !busy && outbox.typed.isEmpty }
    var unsent: Bool { turns.isEmpty && !busy }
    var empty: Bool { turns.isEmpty && canDiscard }

    func send(using luned: Luned, announcements: AnnouncementBus, surface: UUID) {
        guard access(in: luned).canSend, outbox.ready else { return }
        busy = true
        delivery = Task {
            await deliver(using: luned, announcements: announcements, surface: surface)
        }
    }

    func cancel() {
        delivery?.cancel()
    }

    func retry(_ turn: AskTurn, using luned: Luned) {
        guard access(in: luned).canSend, let index = turns.restart(turn) else { return }
        busy = true
        delivery = Task { await redeliver(words: turn.words, into: index, using: luned) }
    }

    private func access(in luned: Luned) -> ComposerAccess {
        ComposerAccess(
            busy: busy,
            reach: luned.machineReaches.first { $0.name == machine }
        )
    }

    private func deliver(using luned: Luned, announcements: AnnouncementBus, surface: UUID) async {
        precondition(busy)
        await deliver(announcements: announcements, surface: surface) { [self] words in
            try luned.send(words, to: chat, on: machine)
        }
    }

    func deliver(
        announcements: AnnouncementBus,
        surface: UUID,
        asking: (String) throws -> Asking
    ) async {
        busy = true
        defer {
            delivery = nil
            busy = false
        }
        var accepted: Asking?
        let outcome = await outbox.send { [self] words in
            let turn = try asking(words)
            try await turn.arrivedUnlessCancelled()
            turns.append(AskTurn(words: words))
            accepted = turn
        }
        if outcome == .cancelled { announcements.post(.cancelled, on: surface) }
        guard let accepted else { return }
        outbox.movedOn()
        precondition(!turns.isEmpty)
        await stream(accepted, into: turns.count - 1)
    }

    private func redeliver(words: String, into index: Int, using luned: Luned) async {
        precondition(busy)
        defer {
            delivery = nil
            busy = false
        }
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
    private static let recentMax = 24
    private(set) var current: ChatThread?
    private(set) var recent: [ChatThread] = []
    var full = false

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
        let existing = recent.first {
            $0.machine == machine && $0.harness == harness && (!freshOnly || $0.unsent)
        }
        return existing ?? ChatThread(machine: machine, harness: harness)
    }

    mutating func show(_ next: ChatThread) {
        guard current !== next else { return }
        recent.removeAll { $0 === next }
        if let current, !current.empty {
            if recent.count == Self.recentMax {
                guard let index = recent.lastIndex(where: { $0.canDiscard }) else {
                    full = true
                    return
                }
                recent.remove(at: index)
            }
            recent.insert(current, at: 0)
        }
        current = next
        assert(recent.count <= Self.recentMax)
        assert(!recent.contains { $0 === next })
    }

    mutating func discard(_ thread: ChatThread, on machine: String) {
        guard current === thread, !thread.busy else { return }
        current = ChatThread(machine: machine, harness: thread.harness)
    }
}
