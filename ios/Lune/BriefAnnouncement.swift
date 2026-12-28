import Foundation
import SwiftUI

extension BriefStatus {
    var settledSpoken: SettledSpoken? {
        switch self {
        case .empty:
            nil
        case .loading:
            SettledSpoken(Spoken("Loading brief…", .low), settles: AnnouncementBus.busySettle)
        case .preparing:
            SettledSpoken(Spoken("Preparing brief…", .low), settles: AnnouncementBus.busySettle)
        case .ready:
            SettledSpoken(Spoken("Brief ready"))
        case .failed(_, let message, _):
            SettledSpoken(Spoken.error(message))
        }
    }
}

enum BriefAnnouncementGate: Equatable {
    case live
    case interruptedBeforeDisconnect
    case readyBeforeDisconnect(LoadedBrief)

    mutating func disconnect(from status: BriefStatus) -> BriefStatus {
        let next = status.disconnected
        switch status {
        case .empty:
            self = .live
        case .ready(let brief):
            if case .interruptedBeforeDisconnect = self {
                break
            }
            self = .readyBeforeDisconnect(brief)
        case .loading(let existing, _, _), .preparing(let existing), .failed(let existing, _, _):
            self = existing == nil ? .live : .interruptedBeforeDisconnect
        }
        return next
    }

    mutating func applyLoaded(_ status: BriefStatus) -> BriefStatus {
        switch status {
        case .ready(let brief):
            if case .readyBeforeDisconnect(let prior) = self, prior == brief {
                return status
            }
            self = .live
        case .empty, .loading, .preparing, .failed:
            self = .live
        }
        return status
    }

    func settledSpoken(
        for status: BriefStatus,
        isTalk: Bool,
        isReached: Bool
    ) -> SettledSpoken? {
        guard isTalk, isReached else { return nil }
        if case .ready(let brief) = status {
            switch self {
            case .live:
                break
            case .interruptedBeforeDisconnect:
                return nil
            case .readyBeforeDisconnect(let prior) where prior == brief:
                return nil
            case .readyBeforeDisconnect:
                break
            }
        }
        return status.settledSpoken
    }
}

extension View {
    func announceTalkBrief(
        _ status: BriefStatus,
        gate: BriefAnnouncementGate,
        isTalk: Bool,
        isReached: Bool,
        surface: UUID
    ) -> some View {
        announce(
            gate.settledSpoken(for: status, isTalk: isTalk, isReached: isReached),
            surface: surface
        )
    }
}
