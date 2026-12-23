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

    static let cancelled = Spoken("Cancelled")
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

    static func addedMachine(_ host: String) -> Spoken {
        Spoken("Added \(host)")
    }

    static func removedMachines(_ removal: MachineRemoval) -> Spoken {
        switch removal.targets {
        case .single(let host):
            return Spoken("Removed \(host)")
        case .multiple:
            let hosts = removal.targets.hosts
            return Spoken("Removed \(hosts.count) machines: \(hosts.joined(separator: ", "))")
        }
    }

    static func movedMachine(_ host: String, to position: Int, of total: Int) -> Spoken {
        precondition(position >= 1 && position <= total, "moved machine position must be in range")
        return Spoken("Moved \(host) to position \(position) of \(total)")
    }

    static func reorderedMachines(
        from before: [String],
        to after: [String],
        moved: IndexSet
    ) -> Spoken? {
        guard before != after else { return nil }
        let movedHosts = moved.compactMap { before.indices.contains($0) ? before[$0] : nil }
        guard !movedHosts.isEmpty else { return nil }
        if movedHosts.count == 1, let host = movedHosts.first,
            let target = after.firstIndex(of: host)
        {
            return movedMachine(host, to: target + 1, of: after.count)
        }
        return Spoken("Reordered \(movedHosts.count) machines")
    }

    static func machinesOffline(_ names: [String]) -> Spoken {
        precondition(!names.isEmpty, "offline machine announcement requires at least one name")
        if names.count == 1, let first = names.first {
            return Spoken("\(first) is offline", .high)
        }
        return Spoken("\(names.count) machines offline: \(names.joined(separator: ", "))", .high)
    }

    static func machinesOnline(_ names: [String]) -> Spoken {
        precondition(!names.isEmpty, "online machine announcement requires at least one name")
        if names.count == 1, let first = names.first {
            return Spoken("\(first) is back online")
        }
        return Spoken("\(names.count) machines back online: \(names.joined(separator: ", "))")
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
    static let searchSettle = Duration.milliseconds(400)

    private(set) var cue = AnnouncementCue()
    private let deliver: (Spoken) -> Void
    private let sleep: (Duration) async throws -> Void
    @ObservationIgnored private var scheduled: ScheduledAnnouncement?
    @ObservationIgnored private var nextToken: UInt64 = 0
    @ObservationIgnored private var surfaces: [UUID] = []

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

    func uncover(_ surface: UUID) {
        close(surface)
        surfaces.append(surface)
    }

    func close(_ surface: UUID) {
        surfaces.removeAll { $0 == surface }
        assert(!surfaces.contains(surface), "a closed surface must not speak")
    }

    func isFrontmost(_ surface: UUID) -> Bool {
        surfaces.last == surface
    }

    private func emit(_ spoken: Spoken) {
        cue.post(spoken)
        deliver(spoken)
    }
}

extension Step {
    private static let spokenCharactersMax = 200
    private static let markdownCharactersMax = 1024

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
        let trimmed = text.drop(while: \.isWhitespace)
        guard !trimmed.isEmpty else { return "" }
        let sample = String(trimmed.prefix(markdownCharactersMax))
        let options = AttributedString.MarkdownParsingOptions(
            interpretedSyntax: .inlineOnlyPreservingWhitespace)
        guard let parsed = try? AttributedString(markdown: sample, options: options) else {
            return sample
        }
        return String(parsed.characters)
    }

    private static func clipped(_ text: String) -> String {
        var result = ""
        result.reserveCapacity(spokenCharactersMax + 1)
        var pendingSpace = false
        var collected = 0
        for character in text {
            if character.isWhitespace {
                if !result.isEmpty {
                    pendingSpace = true
                }
                continue
            }
            if pendingSpace {
                if collected == spokenCharactersMax {
                    result.append("…")
                    return result
                }
                result.append(" ")
                collected += 1
                pendingSpace = false
            }
            if collected == spokenCharactersMax {
                result.append("…")
                return result
            }
            result.append(character)
            collected += 1
        }
        return result
    }
}

extension TurnStop {
    var spoken: Spoken {
        switch self {
        case .failed(let why): .error(why)
        case .cancelled: .cancelled
        }
    }
}

extension Outgoing {
    var spoken: Spoken? {
        guard let told = told() else { return nil }
        switch self {
        case .typing:
            return nil
        case .sending:
            return Spoken(told, .low)
        case .sent:
            return Spoken(told)
        case .failed:
            return Spoken(told, .high)
        }
    }
}

extension AwayMachine {
    var spoken: Spoken {
        switch status {
        case .reaching:
            return Spoken("Reaching \(name)…")
        case .unreached(let why, _):
            let detail = why.summary.trimmingCharacters(in: .whitespacesAndNewlines)
            return detail.isEmpty
                ? Spoken("\(name) is offline", .high)
                : Spoken("\(name) is offline: \(detail)", .high)
        }
    }

    static func transition(
        from before: AwayMachine?,
        to now: AwayMachine?,
        activeHost: String?
    ) -> Spoken? {
        if let now {
            if let before, before.name == now.name, before.spoken == now.spoken {
                return nil
            }
            return now.spoken
        }
        guard let before, activeHost == before.name else { return nil }
        return Spoken("\(before.name) is back online")
    }
}

struct MachineOutages: Equatable {
    private enum Outage {
        case offline
        case retrying
    }

    private var outages: [String: Outage] = [:]

    init(_ machines: [MachineReach]) {
        _ = heard(machines)
    }

    mutating func heard(_ machines: [MachineReach], only: String? = nil) -> [Spoken] {
        var next: [String: Outage] = [:]
        var seen: Set<String> = []
        var offline: [String] = []
        var online: [String] = []
        for machine in machines where seen.insert(machine.name).inserted {
            let before = outages[machine.name]
            let speaks = only == nil || only == machine.name
            switch machine.reached {
            case .unreached:
                next[machine.name] = .offline
                if before != .offline, speaks { offline.append(machine.name) }
            case .reaching:
                if before != nil { next[machine.name] = .retrying }
            case .reached:
                if before != nil, speaks { online.append(machine.name) }
            }
        }
        outages = next
        var news: [Spoken] = []
        if !offline.isEmpty { news.append(.machinesOffline(offline)) }
        if !online.isEmpty { news.append(.machinesOnline(online)) }
        return news
    }
}

extension FilteredWork {
    var searchSpoken: Spoken? {
        guard case .filtered(let query) = mode else { return nil }
        guard hasMatches else { return Spoken("No results for \(query)") }
        let issueCount: Int =
            if case .open(let shown, _) = issues {
                shown.count
            } else {
                0
            }
        let pullCount = pulls.count
        var parts: [String] = []
        if issueCount > 0 {
            parts.append(issueCount == 1 ? "1 issue" : "\(issueCount) issues")
        }
        if pullCount > 0 {
            parts.append(pullCount == 1 ? "1 pull request" : "\(pullCount) pull requests")
        }
        return Spoken("\(parts.joined(separator: ", ")) matching \(query)")
    }
}

struct TurnAnnouncementKey: Equatable {
    let turnID: AskTurn.ID?
    let stepCount: Int
    let stopped: TurnStop?

    init(_ turn: AskTurn?) {
        turnID = turn?.id
        stepCount = turn?.steps.count ?? 0
        stopped = turn?.stopped
    }

    func news(
        for turn: AskTurn?,
        isVisible: Bool,
        voiceOverEnabled: Bool,
        switchControlEnabled: Bool
    ) -> [Spoken] {
        guard isVisible, voiceOverEnabled || switchControlEnabled, let turn else { return [] }
        return turn.spoken(since: self)
    }
}

extension AskTurn {
    func spoken(since before: AskTurn?) -> [Spoken] {
        spoken(since: TurnAnnouncementKey(before))
    }

    func spoken(since before: TurnAnnouncementKey) -> [Spoken] {
        let sameTurn = before.turnID == id
        let heardSteps = sameTurn ? before.stepCount : 0
        let heardStopped = sameTurn ? before.stopped : nil
        let news = steps.dropFirst(heardSteps).compactMap(\.spoken)
        guard let stopped, stopped != heardStopped else { return news }
        return news + [stopped.spoken]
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
