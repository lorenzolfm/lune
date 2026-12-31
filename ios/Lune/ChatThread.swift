import Foundation
import LunePhone
import Observation

struct QueuedPrompt: Identifiable, Equatable {
    let id = UUID()
    let words: String
}

@Observable
final class ChatThread: Identifiable {
    private struct Delivery {
        let id: UUID
        let task: Task<Void, Never>
        var surface: UUID
    }

    private struct Dispatch {
        let id = UUID()
        let announcements: AnnouncementBus
        let canDrain: () -> Bool
        let asking: (String) throws -> Asking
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
    private var departing: QueuedPrompt?
    private var delivery: Delivery?

    init(machine: String, harness: Harness) {
        precondition(!machine.isEmpty, "machine must not be empty")
        self.machine = machine
        self.harness = harness
        self.chat = LunePhone.Chat(harness: harness)
    }

    var busy: Bool { delivery != nil }

    var waiting: Bool { busy && !outbox.locked }

    var waitingAnnouncement: SettledSpoken? {
        waiting ? .waiting(for: harness.title) : nil
    }

    var canDiscard: Bool { !busy && outbox.typed.isEmpty && queued.isEmpty }
    var unsent: Bool { turns.isEmpty && !busy }
    var empty: Bool { turns.isEmpty && canDiscard }

    func send(using luned: Luned, announcements: AnnouncementBus, surface: UUID) {
        let currentAccess = access(in: luned)
        if currentAccess.canQueue {
            enqueue()
        } else if currentAccess.canSend {
            send(by: dispatch(using: luned, announcements: announcements), on: surface)
        }
    }

    func send(
        announcements: AnnouncementBus,
        surface: UUID,
        asking: @escaping (String) throws -> Asking
    ) {
        send(
            by: Dispatch(announcements: announcements, canDrain: { true }, asking: asking),
            on: surface)
    }

    func sendNow(
        _ id: QueuedPrompt.ID,
        using luned: Luned,
        announcements: AnnouncementBus,
        surface: UUID
    ) {
        guard isReached(in: luned) else { return }
        sendNow(id, by: dispatch(using: luned, announcements: announcements), on: surface)
    }

    func sendNow(
        _ id: QueuedPrompt.ID,
        announcements: AnnouncementBus,
        surface: UUID,
        asking: @escaping (String) throws -> Asking
    ) {
        sendNow(
            id,
            by: Dispatch(announcements: announcements, canDrain: { true }, asking: asking),
            on: surface)
    }

    func cancel(on surface: UUID? = nil) {
        if let surface {
            delivery?.surface = surface
        }
        delivery?.task.cancel()
    }

    func retry(
        _ turn: AskTurn, using luned: Luned, announcements: AnnouncementBus, surface: UUID
    ) {
        guard access(in: luned).canSend, let index = turns.restart(turn) else { return }
        let dispatch = dispatch(using: luned, announcements: announcements)
        begin(dispatch, on: surface) { [self] in
            await redeliver(turn.words, into: index, by: dispatch)
        }
    }

    private func send(by dispatch: Dispatch, on surface: UUID) {
        guard !busy, outbox.ready else { return }
        begin(dispatch, on: surface) { [self] in
            await deliver(by: dispatch)
        }
    }

    private func sendNow(_ id: QueuedPrompt.ID, by dispatch: Dispatch, on surface: UUID) {
        guard queued.contains(where: { $0.id == id }) else { return }
        begin(dispatch, on: surface) { [self] in
            guard let item = queued.first(where: { $0.id == id }) else { return }
            if await sendQueued(item, by: dispatch) {
                await drainQueue(by: dispatch)
            }
        }
    }

    private func begin(
        _ dispatch: Dispatch, on surface: UUID, _ work: @escaping () async -> Void
    ) {
        let previous = delivery?.task
        previous?.cancel()
        delivery = Delivery(
            id: dispatch.id,
            task: Task {
                await previous?.value
                await work()
                if delivery?.id == dispatch.id {
                    delivery = nil
                }
            },
            surface: surface
        )
    }

    private func dispatch(using luned: Luned, announcements: AnnouncementBus) -> Dispatch {
        Dispatch(
            announcements: announcements,
            canDrain: { [self] in isReached(in: luned) },
            asking: { [self] words in try luned.send(words, to: chat, on: machine) }
        )
    }

    private func isReached(in luned: Luned) -> Bool {
        luned.machineReaches.first { $0.name == machine }?.isReached == true
    }

    private func access(in luned: Luned) -> ComposerAccess {
        ComposerAccess(
            busy: busy,
            reach: luned.machineReaches.first { $0.name == machine },
            queue: composerQueue
        )
    }

    private func announceCancelled(_ dispatch: Dispatch) {
        guard let delivery, delivery.id == dispatch.id else { return }
        dispatch.announcements.post(.cancelled, on: delivery.surface)
    }

    private func deliver(by dispatch: Dispatch) async {
        precondition(busy, "deliver requires an active delivery")
        var accepted: Asking?
        let outcome = await outbox.send { [self] words in
            let turn = try dispatch.asking(words)
            try await turn.arrivedUnlessCancelled()
            turns.append(AskTurn(words: words))
            accepted = turn
        }
        if outcome == .cancelled {
            announceCancelled(dispatch)
        }
        guard let accepted else { return }
        outbox.movedOn()
        precondition(!turns.isEmpty)
        if await stream(accepted, into: turns.count - 1) {
            await drainQueue(by: dispatch)
        }
    }

    private func redeliver(_ words: String, into index: Int, by dispatch: Dispatch) async {
        precondition(busy, "redeliver requires an active delivery")
        do {
            let turn = try dispatch.asking(words)
            try await turn.arrivedUnlessCancelled()
            if await stream(turn, into: index) {
                await drainQueue(by: dispatch)
            }
        } catch {
            turns[index].stopped = .current(error)
        }
    }

    private func stream(_ accepted: Asking, into index: Int) async -> Bool {
        var completed = false
        do {
            while let step = try await accepted.nextUnlessCancelled() {
                turns[index].append(step)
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
            for step in turn.renderedSteps {
                if case .said(let text, _) = step.content {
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

extension ChatThread {
    var canQueue: Bool { queued.count + (departing == nil ? 0 : 1) < Self.queueMax }
    var composerQueue: ComposerQueue { canQueue ? .open : .full }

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
        guard !outbox.locked, let item = queued.first(where: { $0.id == id }) else {
            return false
        }
        let loaded =
            replacingDraft ? outbox.replaceDraft(item.words) : outbox.loadDraft(item.words)
        return loaded && removeQueued(id) != nil
    }

    @discardableResult
    func removeQueued(_ id: QueuedPrompt.ID) -> QueuedPrompt? {
        guard let index = queued.firstIndex(where: { $0.id == id }) else { return nil }
        return queued.remove(at: index)
    }

    private func drainQueue(by dispatch: Dispatch) async {
        while dispatch.canDrain(), let next = queued.first {
            guard await sendQueued(next, by: dispatch) else { return }
        }
    }

    private func sendQueued(_ item: QueuedPrompt, by dispatch: Dispatch) async -> Bool {
        precondition(busy, "sendQueued requires an active delivery")
        precondition(departing == nil, "one queued prompt departs at a time")
        guard !Task.isCancelled, removeQueued(item.id) != nil else { return false }
        departing = item
        let arrival: Result<Asking, Error>
        do {
            let turn = try dispatch.asking(item.words)
            try await turn.arrivedUnlessCancelled()
            arrival = .success(turn)
        } catch {
            arrival = .failure(error)
        }
        departing = nil
        switch arrival {
        case .success(let accepted):
            turns.append(AskTurn(words: item.words))
            return await stream(accepted, into: turns.count - 1)
        case .failure(let error) where Task.isCancelled || error is CancellationError:
            queued.insert(item, at: 0)
            assert(queued.count <= Self.queueMax)
            announceCancelled(dispatch)
            return false
        case .failure(let error):
            turns.append(AskTurn(words: item.words, stopped: .current(error)))
            trimTranscript()
            return false
        }
    }
}
