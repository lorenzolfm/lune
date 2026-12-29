import Foundation
import SwiftUI

enum AnnouncementSurface: Equatable {
    case owned(UUID? = nil)
    case borrowed(UUID)

    var managesLifecycle: Bool {
        switch self {
        case .owned: true
        case .borrowed: false
        }
    }

    func resolved(fallback: UUID) -> UUID {
        switch self {
        case .owned(let surface): surface ?? fallback
        case .borrowed(let surface): surface
        }
    }
}

final class SettledAnnouncementTracker {
    private enum Phase: Equatable {
        case idle
        case pending(SettledSpoken, PendingAnnouncement, UInt64)
        case spoken(Spoken)
    }

    private var phase: Phase = .idle
    private var generation: UInt64 = 0

    func cancelIfChanged(_ now: SettledSpoken?, in bus: AnnouncementBus) {
        if case .pending(let scheduled, let token, _) = phase, scheduled != now {
            bus.cancel(token)
            phase = .idle
        }
    }

    func reset(in bus: AnnouncementBus) {
        if case .pending(_, let token, _) = phase {
            bus.cancel(token)
        }
        phase = .idle
    }

    func sync(
        _ now: SettledSpoken?,
        isActive: Bool,
        surface: UUID,
        in bus: AnnouncementBus
    ) {
        guard let now else {
            reset(in: bus)
            return
        }
        guard isActive, bus.isFrontmost(surface) else {
            cancelPending(in: bus)
            return
        }
        switch phase {
        case .spoken(let already) where already == now.spoken:
            return
        case .pending(let scheduled, let token, _)
        where scheduled == now && bus.isPending(token):
            return
        case .pending(_, let token, _):
            bus.cancel(token)
        case .idle, .spoken:
            break
        }
        schedule(now, surface: surface, in: bus)
    }

    private func schedule(_ now: SettledSpoken, surface: UUID, in bus: AnnouncementBus) {
        if now.settles == .zero {
            bus.post(now.spoken, on: surface)
            phase = .spoken(now.spoken)
            return
        }
        generation &+= 1
        let id = generation
        let token = bus.post(now.spoken, settles: now.settles, on: surface) { [weak self] in
            self?.finish(now.spoken, generation: id)
        }
        if bus.isPending(token) {
            phase = .pending(now, token, id)
        } else {
            phase = .idle
        }
    }

    private func cancelPending(in bus: AnnouncementBus) {
        if case .pending(_, let token, _) = phase {
            bus.cancel(token)
            phase = .idle
        }
    }

    private func finish(_ spoken: Spoken, generation id: UInt64) {
        if case .pending(_, _, let current) = phase, current == id {
            phase = .spoken(spoken)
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
    let surface: AnnouncementSurface
    @Environment(AnnouncementBus.self) private var announcements
    @State private var fallbackSurface = UUID()
    @State private var tracker = SettledAnnouncementTracker()

    private var activeSurface: UUID { surface.resolved(fallback: fallbackSurface) }

    func body(content: Content) -> some View {
        let trigger = SettledStatusTrigger(status: status, isActive: isActive)
        content
            .onAppear {
                if surface.managesLifecycle, isActive { announcements.uncover(activeSurface) }
            }
            .onDisappear {
                tracker.reset(in: announcements)
                if surface.managesLifecycle { announcements.close(activeSurface) }
            }
            .onChange(of: isActive) { _, active in
                if surface.managesLifecycle {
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
            surface: .owned(surface)
        )
    }

    func announce(
        _ status: SettledSpoken?,
        isActive: Bool = true,
        surface: UUID? = nil
    ) -> some View {
        announce(status, isActive: isActive, surface: .owned(surface))
    }

    func announce(
        _ status: SettledSpoken?,
        isActive: Bool = true,
        surface: AnnouncementSurface
    ) -> some View {
        modifier(
            SettledStatusAnnouncement(
                status: status,
                isActive: isActive,
                surface: surface
            )
        )
    }
}
