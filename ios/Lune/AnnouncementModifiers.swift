import Foundation
import LunePhone
import SwiftUI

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

struct MachineProjectError: Equatable {
    let name: String
    let error: String?

    init(name: String, error: String?) {
        precondition(!name.isEmpty, "machine name must not be empty")
        self.name = name
        self.error = error
    }

    init(_ machine: Machine) {
        if case .unkept(let why) = machine.held {
            self.init(name: machine.name, error: why)
        } else {
            self.init(name: machine.name, error: nil)
        }
    }
}

struct MachineProjectErrors: Equatable {
    private var errors: [String: String] = [:]

    init(_ machines: [MachineProjectError]) {
        _ = heard(machines)
    }

    mutating func heard(_ machines: [MachineProjectError]) -> [Spoken] {
        var next: [String: String] = [:]
        var seen: Set<String> = []
        var news: [Spoken] = []
        for machine in machines where seen.insert(machine.name).inserted {
            guard let raw = machine.error else { continue }
            let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            next[machine.name] = trimmed
            if errors[machine.name] != trimmed {
                news.append(Spoken.projectListError(on: machine.name, reason: trimmed))
            }
        }
        errors = next
        return news
    }
}

private struct ScrollbackAnnouncement: ViewModifier {
    private static let settles = Duration.milliseconds(400)

    let scrollback: Scrollback?
    let isActive: Bool
    let surface: UUID?
    let managesSurface: Bool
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
            .announce(
                status.map { SettledSpoken($0, settles: ScrollbackAnnouncement.settles) },
                isActive: isActive,
                surface: surface,
                managesSurface: managesSurface
            )
    }
}

private struct TurnAnnouncement: ViewModifier {
    let turn: AskTurn?
    let surface: UUID?
    @Environment(AnnouncementBus.self) private var announcements
    @Environment(\.accessibilityVoiceOverEnabled) private var voiceOverEnabled
    @Environment(\.accessibilitySwitchControlEnabled) private var switchControlEnabled
    @State private var fallbackSurface = UUID()

    private var activeSurface: UUID { surface ?? fallbackSurface }

    func body(content: Content) -> some View {
        content
            .onAppear { announcements.uncover(activeSurface) }
            .onDisappear { announcements.close(activeSurface) }
            .onChange(of: TurnAnnouncementKey(turn)) { before, _ in
                let news = before.news(
                    for: turn,
                    isVisible: announcements.isFrontmost(activeSurface),
                    voiceOverEnabled: voiceOverEnabled,
                    switchControlEnabled: switchControlEnabled
                )
                for spoken in news {
                    announcements.post(spoken, on: activeSurface)
                }
            }
    }
}

extension AnnouncementBus {
    func setActive(_ active: Bool, surface: UUID) {
        if active {
            uncover(surface)
        } else {
            close(surface)
        }
    }
}

private struct ReachabilityAnnouncement: ViewModifier {
    let machine: MachineReach?
    var isActive = true
    var surface: UUID?
    @Environment(AnnouncementBus.self) private var announcements
    @State private var fallbackSurface = UUID()

    private var activeSurface: UUID { surface ?? fallbackSurface }

    func body(content: Content) -> some View {
        content
            .onAppear { if isActive { announcements.uncover(activeSurface) } }
            .onDisappear { announcements.close(activeSurface) }
            .onChange(of: isActive) { _, active in
                announcements.setActive(active, surface: activeSurface)
            }
            .onChange(of: machine) { before, now in
                guard isActive else { return }
                if let spoken = AwayMachine.transition(
                    from: before?.away, to: now?.away, activeHost: now?.name)
                {
                    announcements.post(spoken, on: activeSurface)
                }
            }
    }
}

private struct OfflineMachinesAnnouncement: ViewModifier {
    let reaches: [MachineReach]
    let only: String?
    let surface: UUID?
    @Environment(AnnouncementBus.self) private var announcements
    @State private var fallbackSurface = UUID()
    @State private var outages = MachineOutages([])

    private var activeSurface: UUID { surface ?? fallbackSurface }

    func body(content: Content) -> some View {
        content
            .onAppear {
                outages = MachineOutages(reaches)
                announcements.uncover(activeSurface)
            }
            .onDisappear { announcements.close(activeSurface) }
            .onChange(of: reaches) { _, now in
                let news = outages.heard(now, only: only)
                guard announcements.isFrontmost(activeSurface) else { return }
                for spoken in news {
                    announcements.post(spoken, on: activeSurface)
                }
            }
    }
}

private struct SettledStatusTrigger: Equatable {
    let status: SettledSpoken?
    let isActive: Bool
}

private struct SettledStatusAnnouncement: ViewModifier {
    let status: SettledSpoken?
    let isActive: Bool
    let surface: UUID?
    var managesSurface = true
    @Environment(AnnouncementBus.self) private var announcements
    @State private var fallbackSurface = UUID()
    @State private var tracker = SettledAnnouncementTracker()

    private var activeSurface: UUID { surface ?? fallbackSurface }

    func body(content: Content) -> some View {
        let trigger = SettledStatusTrigger(status: status, isActive: isActive)
        content
            .onAppear {
                if managesSurface, isActive { announcements.uncover(activeSurface) }
            }
            .onDisappear {
                tracker.reset(in: announcements)
                if managesSurface { announcements.close(activeSurface) }
            }
            .onChange(of: isActive) { _, active in
                if managesSurface {
                    announcements.setActive(active, surface: activeSurface)
                }
                if !active {
                    tracker.reset(in: announcements)
                }
            }
            .onChange(of: status) { _, now in
                tracker.cancelIfChanged(now, in: announcements)
            }
            .task(id: trigger) {
                guard !Task.isCancelled else { return }
                tracker.sync(
                    status, isActive: isActive, surface: activeSurface, in: announcements)
            }
    }
}

private struct ProjectErrorsAnnouncement: ViewModifier {
    let machines: [MachineProjectError]
    let surface: UUID?
    @Environment(AnnouncementBus.self) private var announcements
    @State private var fallbackSurface = UUID()
    @State private var tracker = MachineProjectErrors([])

    private var activeSurface: UUID { surface ?? fallbackSurface }

    func body(content: Content) -> some View {
        content
            .onAppear {
                tracker = MachineProjectErrors(machines)
                announcements.uncover(activeSurface)
            }
            .onDisappear { announcements.close(activeSurface) }
            .onChange(of: machines) { _, now in
                let news = tracker.heard(now)
                guard announcements.isFrontmost(activeSurface) else { return }
                for spoken in news {
                    announcements.post(spoken, on: activeSurface)
                }
            }
    }
}

extension View {
    func announce(
        _ status: Spoken?,
        settles: Duration = .zero,
        isActive: Bool = true,
        surface: UUID? = nil
    ) -> some View {
        announce(
            status.map { SettledSpoken($0, settles: settles) },
            isActive: isActive,
            surface: surface
        )
    }

    func announce(
        _ status: SettledSpoken?,
        isActive: Bool = true,
        surface: UUID? = nil,
        managesSurface: Bool = true
    ) -> some View {
        modifier(
            SettledStatusAnnouncement(
                status: status,
                isActive: isActive,
                surface: surface,
                managesSurface: managesSurface
            )
        )
    }

    func announceScrollback(
        _ scrollback: Scrollback?,
        isActive: Bool = true,
        surface: UUID? = nil,
        managesSurface: Bool = true
    ) -> some View {
        modifier(
            ScrollbackAnnouncement(
                scrollback: scrollback,
                isActive: isActive,
                surface: surface,
                managesSurface: managesSurface
            )
        )
    }

    func announceNews(of turn: AskTurn?, surface: UUID? = nil) -> some View {
        modifier(TurnAnnouncement(turn: turn, surface: surface))
    }

    func announceReachability(
        of machine: MachineReach?, isActive: Bool = true, surface: UUID? = nil
    ) -> some View {
        modifier(ReachabilityAnnouncement(machine: machine, isActive: isActive, surface: surface))
    }

    func announceOfflineMachines(
        _ machines: [Machine], only: String? = nil, surface: UUID? = nil
    ) -> some View {
        announceOfflineMachines(machines.map(MachineReach.init), only: only, surface: surface)
    }

    func announceOfflineMachines(
        _ reaches: [MachineReach], only: String? = nil, surface: UUID? = nil
    ) -> some View {
        modifier(OfflineMachinesAnnouncement(reaches: reaches, only: only, surface: surface))
    }

    func announceProjectErrors(of machines: [Machine], surface: UUID? = nil) -> some View {
        announceProjectErrors(of: machines.map(MachineProjectError.init), surface: surface)
    }

    func announceProjectErrors(
        of machines: [MachineProjectError], surface: UUID? = nil
    ) -> some View {
        modifier(ProjectErrorsAnnouncement(machines: machines, surface: surface))
    }
}
