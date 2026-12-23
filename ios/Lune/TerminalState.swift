import Accessibility
import LunePhone

struct TerminalViewing: Equatable {
    let opens: UInt64
    let active: Bool

    var shouldStream: Bool { active }
}

struct TerminalSizeHolding: Equatable {
    let opens: UInt64
    let active: Bool
    let wanted: Bool
    let ready: Bool

    var shouldHold: Bool { active && wanted && ready }
}

struct TerminalLifecycle: Equatable {
    let isActive: Bool
    let isSceneActive: Bool

    var isForegroundActive: Bool { isActive && isSceneActive }

    func viewing(opens: UInt64) -> TerminalViewing {
        TerminalViewing(opens: opens, active: isForegroundActive)
    }

    func sizeHolding(
        opens: UInt64,
        sizeMode: SizeMode,
        isShown: Bool,
        hasViewport: Bool
    ) -> TerminalSizeHolding {
        TerminalSizeHolding(
            opens: opens,
            active: isForegroundActive,
            wanted: sizeMode.wantsPhone,
            ready: isShown && hasViewport)
    }

    func shouldRetry(routeReached: Bool, seeing: Seeing) -> Bool {
        routeReached && isForegroundActive && seeing.awaitsFrames
    }
}

enum Seeing {
    case opening
    case shown(TerminalGrid, through: TerminalView)
    case paused(TerminalGrid)
    case reopening(TerminalGrid)
    case closed
    case ended(String, last: TerminalGrid?)

    var grid: TerminalGrid? {
        switch self {
        case .shown(let grid, _), .paused(let grid), .reopening(let grid): grid
        case .ended(_, let last): last
        case .opening, .closed: nil
        }
    }

    var awaitsFrames: Bool {
        switch self {
        case .opening, .paused, .reopening, .ended: true
        case .shown, .closed: false
        }
    }

    var resumed: Seeing {
        switch self {
        case .paused(let grid): .reopening(grid)
        case .opening, .shown, .reopening, .closed, .ended: self
        }
    }

    func status(failed: String?) -> Spoken? {
        switch self {
        case .ended(let why, _): Spoken("Disconnected: \(why)", .high)
        case .reopening: Spoken("Reconnecting to the terminal")
        case .closed: Spoken("The terminal closed")
        case .opening, .shown, .paused: failed.map(Spoken.error)
        }
    }

    mutating func apply(_ delta: GridDelta, from view: TerminalView) {
        guard case .shown(var grid, let shownBy) = self, shownBy === view else {
            preconditionFailure("terminal delta arrived before a shown grid from this view")
        }
        grid.apply(delta)
        self = .shown(grid, through: view)
    }
}

enum SizeMode {
    case wantPhone
    case opening(SizeHold)
    case holding(SizeHold)
    case desktop, takenBack, dropped, unsupported

    var wantsPhone: Bool {
        switch self {
        case .wantPhone, .opening, .holding: true
        case .desktop, .takenBack, .dropped, .unsupported: false
        }
    }

    var isHolding: Bool { if case .holding = self { true } else { false } }

    var activeHold: SizeHold? {
        switch self {
        case .opening(let hold), .holding(let hold): hold
        case .wantPhone, .desktop, .takenBack, .dropped, .unsupported: nil
        }
    }

    var notice: String? { if case .takenBack = self { "Desktop took back control" } else { nil } }

    var toggled: SizeMode? {
        switch self {
        case .wantPhone, .opening, .holding: .desktop
        case .desktop, .takenBack, .dropped: .wantPhone
        case .unsupported: nil
        }
    }

    var retried: SizeMode {
        switch self {
        case .dropped, .unsupported: .wantPhone
        case .wantPhone, .opening, .holding, .desktop, .takenBack: self
        }
    }

    var dismissed: SizeMode {
        switch self {
        case .takenBack: .desktop
        case .wantPhone, .opening, .holding, .desktop, .dropped, .unsupported: self
        }
    }
}
