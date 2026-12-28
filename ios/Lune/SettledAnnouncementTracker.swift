import Foundation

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
