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
    @Environment(\.accessibilityVoiceOverEnabled) private var voiceOverEnabled
    @Environment(\.accessibilitySwitchControlEnabled) private var switchControlEnabled
    @State private var isVisible = false

    func body(content: Content) -> some View {
        content
            .onAppear { isVisible = true }
            .onDisappear { isVisible = false }
            .onChange(of: TurnAnnouncementKey(turn)) { before, _ in
                let news = before.news(
                    for: turn,
                    isVisible: isVisible,
                    voiceOverEnabled: voiceOverEnabled,
                    switchControlEnabled: switchControlEnabled
                )
                for spoken in news {
                    spoken.post()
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
    let isActive: Bool
    @Environment(AnnouncementBus.self) private var announcements
    @State private var surface = UUID()

    init(machine: MachineReach?, isActive: Bool = true) {
        self.machine = machine
        self.isActive = isActive
    }

    func body(content: Content) -> some View {
        content
            .onAppear {
                if isActive {
                    announcements.uncover(surface)
                }
            }
            .onDisappear { announcements.close(surface) }
            .onChange(of: isActive) { _, active in
                announcements.setActive(active, surface: surface)
            }
            .onChange(of: machine) { before, now in
                guard isActive, announcements.isFrontmost(surface) else { return }
                AwayMachine.transition(
                    from: before?.away, to: now?.away, activeHost: now?.name)?.post()
            }
    }
}

private struct OfflineMachinesAnnouncement: ViewModifier {
    let reaches: [MachineReach]
    let only: String?
    @Environment(AnnouncementBus.self) private var announcements
    @State private var surface = UUID()
    @State private var outages = MachineOutages([])

    func body(content: Content) -> some View {
        content
            .onAppear {
                outages = MachineOutages(reaches)
                announcements.uncover(surface)
            }
            .onDisappear { announcements.close(surface) }
            .onChange(of: reaches) { _, now in
                let news = outages.heard(now, only: only)
                guard announcements.isFrontmost(surface) else { return }
                for spoken in news {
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

    func announceReachability(of machine: MachineReach?, isActive: Bool = true) -> some View {
        modifier(ReachabilityAnnouncement(machine: machine, isActive: isActive))
    }

    func announceOfflineMachines(_ machines: [Machine], only: String? = nil) -> some View {
        announceOfflineMachines(machines.map(MachineReach.init), only: only)
    }

    func announceOfflineMachines(_ reaches: [MachineReach], only: String? = nil) -> some View {
        modifier(OfflineMachinesAnnouncement(reaches: reaches, only: only))
    }
}
