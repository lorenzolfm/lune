import Accessibility
import Foundation
import LunePhone
import Observation
import SwiftUI

typealias AnnouncementPriority =
    AttributeScopes.AccessibilityAttributes.AnnouncementPriorityAttribute.AnnouncementPriority

struct Spoken: Equatable {
    let text: String
    let priority: AnnouncementPriority

    init(_ text: String, _ priority: AnnouncementPriority = .default) {
        self.text = text
        self.priority = priority
    }

    static func error(_ why: String) -> Spoken {
        Spoken("Error: \(why)", .high)
    }

    func post() {
        var words = AttributedString(text)
        words.accessibilitySpeechAnnouncementPriority = priority
        AccessibilityNotification.Announcement(words).post()
    }

    static let markingNeedDone = Spoken("Marking done…", .low)
    static let markedNeedDone = Spoken("Marked done")

    static func closingView(_ title: String) -> Spoken {
        Spoken("Closing \(title)…", .low)
    }

    static func closedView(_ title: String) -> Spoken {
        Spoken("Closed \(title)")
    }

    static func closingWorktree(_ name: String) -> Spoken {
        Spoken("Closing \(name)…", .low)
    }

    static func closedWorktree(_ name: String) -> Spoken {
        Spoken("Closed \(name)")
    }

    static func startingFlow(worktree: String, interactive: Bool) -> Spoken {
        Spoken(
            interactive
                ? "Starting interactive flow on \(worktree)…"
                : "Starting flow on \(worktree)…",
            .low)
    }

    static func startedFlow(worktree: String, interactive: Bool) -> Spoken {
        Spoken(
            interactive
                ? "Started interactive flow on \(worktree)"
                : "Started flow on \(worktree)")
    }

    static func removingOvernightOrder(_ order: OvernightOrder) -> Spoken {
        Spoken("Removing #\(order.issueNumber)…", .low)
    }

    static func removedOvernightOrder(_ order: OvernightOrder) -> Spoken {
        Spoken("Removed #\(order.issueNumber)")
    }

    static func clearingOvernightOrders(on machine: String) -> Spoken {
        Spoken("Clearing orders on \(machine)…", .low)
    }

    static func clearedOvernightOrders(on machine: String) -> Spoken {
        Spoken("Cleared orders on \(machine)")
    }
}

struct AnnouncementCue: Equatable {
    private(set) var sequence: UInt64 = 0
    private(set) var spoken: Spoken?

    init() {}

    mutating func post(_ spoken: Spoken) {
        sequence &+= 1
        self.spoken = spoken
    }
}

struct PendingAnnouncement: Equatable {
    fileprivate let token: UInt64?
}

private struct ScheduledAnnouncement {
    let token: UInt64
    let task: Task<Void, Never>
}

@Observable
final class AnnouncementBus {
    static let busySettle = Duration.milliseconds(300)

    private(set) var cue = AnnouncementCue()
    private let deliver: (Spoken) -> Void
    private let sleep: (Duration) async throws -> Void
    @ObservationIgnored private var scheduled: ScheduledAnnouncement?
    @ObservationIgnored private var nextToken: UInt64 = 0

    init(
        deliver: @escaping (Spoken) -> Void = { $0.post() },
        sleep: @escaping (Duration) async throws -> Void = { try await Task.sleep(for: $0) }
    ) {
        self.deliver = deliver
        self.sleep = sleep
    }

    @discardableResult
    func post(_ spoken: Spoken, settles: Duration = .zero) -> PendingAnnouncement {
        precondition(settles >= .zero, "announcement settle delay must not be negative")
        cancelPending()
        guard settles > .zero else {
            emit(spoken)
            return PendingAnnouncement(token: nil)
        }
        nextToken &+= 1
        let token = nextToken
        let wait = sleep
        let task = Task { [weak self] in
            do {
                try await wait(settles)
            } catch {
                return
            }
            guard !Task.isCancelled, let self, self.scheduled?.token == token else { return }
            self.scheduled = nil
            self.emit(spoken)
        }
        scheduled = ScheduledAnnouncement(token: token, task: task)
        return PendingAnnouncement(token: token)
    }

    func cancel(_ pending: PendingAnnouncement) {
        guard let token = pending.token, scheduled?.token == token else { return }
        cancelPending()
    }

    func cancelPending() {
        scheduled?.task.cancel()
        scheduled = nil
    }

    private func emit(_ spoken: Spoken) {
        cue.post(spoken)
        deliver(spoken)
    }
}

extension FlowControl {
    func busySpoken(worktree: String) -> Spoken {
        switch self {
        case .advance: Spoken("Advancing \(worktree)…", .low)
        case .autoRest: Spoken("Automating \(worktree)…", .low)
        case .pause: Spoken("Pausing \(worktree)…", .low)
        case .resume: Spoken("Resuming \(worktree)…", .low)
        case .retryStep: Spoken("Retrying step on \(worktree)…", .low)
        case .skipStep: Spoken("Skipping step on \(worktree)…", .low)
        case .takeOver: Spoken("Taking over \(worktree)…", .low)
        case .dismissNotice: Spoken("Dismissing notice on \(worktree)…", .low)
        case .abort: Spoken("Aborting flow on \(worktree)…", .low)
        }
    }

    func completedSpoken(worktree: String, harness: Harness? = nil) -> Spoken {
        assertValidHarness(harness)
        switch self {
        case .advance:
            return Spoken("Advanced \(worktree)")
        case .autoRest:
            return Spoken("Automating the rest of \(worktree)")
        case .pause:
            return Spoken("Paused \(worktree)")
        case .resume:
            return Self.withHarness("Resumed \(worktree)", harness)
        case .retryStep:
            return Self.withHarness("Retried step on \(worktree)", harness)
        case .skipStep:
            return Spoken("Skipped step on \(worktree)")
        case .takeOver:
            return Spoken("Took over \(worktree)")
        case .dismissNotice:
            return Spoken("Dismissed notice on \(worktree)")
        case .abort:
            return Spoken("Aborted flow on \(worktree)")
        }
    }

    private func assertValidHarness(_ harness: Harness?) {
        precondition(
            harness == nil || supportsHarnessSwitch,
            "only resume and retryStep accept a harness override")
    }

    private static func withHarness(_ base: String, _ harness: Harness?) -> Spoken {
        guard let harness else { return Spoken(base) }
        return Spoken("\(base) with \(harness.title)")
    }
}

extension OvernightQueueEntry {
    func spoken(since before: OvernightQueueEntry?) -> [Spoken] {
        let heard = before?.machine == machine ? before : nil
        var result: [Spoken] = []
        if let stopped = Self.normalized(stopped), stopped != Self.normalized(heard?.stopped) {
            let text =
                stopped.isEmpty
                ? "Overnight queue on \(machine) stopped"
                : "Overnight queue on \(machine) stopped: \(stopped)"
            result.append(Spoken(text, .high))
        }
        let seenNotices = Set((heard?.queue.notices ?? []).compactMap(Self.nonEmptyNotice))
        var announcedNotices: Set<String> = []
        for notice in queue.notices.compactMap(Self.nonEmptyNotice)
        where !seenNotices.contains(notice) {
            if announcedNotices.insert(notice).inserted {
                result.append(Spoken("Overnight queue on \(machine) notice: \(notice)"))
            }
        }
        return result
    }

    private static func normalized(_ text: String?) -> String? {
        text?.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private static func nonEmptyNotice(_ notice: String) -> String? {
        let trimmed = notice.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }
}

extension Step {
    private static let spokenCharactersMax = 200

    var spoken: Spoken? {
        switch self {
        case .said(let text):
            let words = Step.clipped(Step.withoutMarkdown(text))
            return words.isEmpty ? nil : Spoken(words, .low)
        case .ran(_, let command):
            return Spoken("Ran \(Step.clipped(command))", .low)
        case .denied:
            return .error("A command was denied")
        }
    }

    private static func withoutMarkdown(_ text: String) -> String {
        let options = AttributedString.MarkdownParsingOptions(
            interpretedSyntax: .inlineOnlyPreservingWhitespace)
        guard let parsed = try? AttributedString(markdown: text, options: options) else {
            return text
        }
        return String(parsed.characters)
    }

    private static func clipped(_ text: String) -> String {
        let collapsed = text.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        guard collapsed.count > spokenCharactersMax else { return collapsed }
        return "\(collapsed.prefix(spokenCharactersMax))…"
    }
}

extension TurnStop {
    var spoken: Spoken {
        switch self {
        case .failed(let why): .error(why)
        case .cancelled: Spoken("Cancelled")
        }
    }
}

extension AskTurn {
    func spoken(since before: AskTurn?) -> [Spoken] {
        let heard = before?.id == id ? before : nil
        let steps = steps.dropFirst(heard?.steps.count ?? 0).compactMap(\.spoken)
        guard let stopped, stopped != heard?.stopped else { return steps }
        return steps + [stopped.spoken]
    }
}

struct Scrollback: Equatable {
    let back: UInt32
    let total: UInt32

    func spoken(since before: Scrollback) -> Spoken? {
        guard back > 0 else {
            return before.back > 0 ? Spoken("Returned to live view") : nil
        }
        let stayed = before.back > 0 && before.above == above
        return stayed ? nil : Spoken("\(back) of \(total) lines back")
    }

    private var above: UInt32 {
        precondition(back <= total, "a view is never further back than its scrollback")
        return total - back
    }
}

private struct StatusAnnouncement: ViewModifier {
    let status: Spoken?
    let settles: Duration
    @State private var announced: Spoken?

    func body(content: Content) -> some View {
        content.task(id: status) {
            guard let status else {
                announced = nil
                return
            }
            guard status != announced else { return }
            do {
                try await Task.sleep(for: settles)
            } catch {
                return
            }
            announced = status
            status.post()
        }
    }
}

private struct ScrollbackAnnouncement: ViewModifier {
    private static let settles = Duration.milliseconds(400)

    let scrollback: Scrollback?
    @State private var status: Spoken?

    func body(content: Content) -> some View {
        content
            .onChange(of: scrollback) { before, now in
                guard let before, let now else {
                    status = nil
                    return
                }
                if let spoken = now.spoken(since: before) {
                    status = spoken
                }
            }
            .announce(status, settles: ScrollbackAnnouncement.settles)
    }
}

private struct TurnAnnouncement: ViewModifier {
    let turn: AskTurn?
    @State private var isVisible = false

    func body(content: Content) -> some View {
        content
            .onAppear { isVisible = true }
            .onDisappear { isVisible = false }
            .onChange(of: turn) { before, now in
                guard isVisible, let now else { return }
                for spoken in now.spoken(since: before) {
                    spoken.post()
                }
            }
    }
}

extension View {
    func announce(_ status: Spoken?, settles: Duration = .zero) -> some View {
        modifier(StatusAnnouncement(status: status, settles: settles))
    }

    func announceScrollback(_ scrollback: Scrollback?) -> some View {
        modifier(ScrollbackAnnouncement(scrollback: scrollback))
    }

    func announceNews(of turn: AskTurn?) -> some View {
        modifier(TurnAnnouncement(turn: turn))
    }
}
