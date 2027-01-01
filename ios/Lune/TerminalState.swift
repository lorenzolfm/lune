import Accessibility
import LunePhone

struct TerminalPlace: Hashable {
    let terminal: TerminalKey
    let title: String
}

enum TerminalRun: Equatable {
    case idle
    case running(opens: UInt64)
}

struct TerminalLifecycle {
    let isActive: Bool
    let isSceneActive: Bool
    let opens: UInt64

    var viewing: TerminalRun {
        isActive && isSceneActive ? .running(opens: opens) : .idle
    }

    func sizeHolding(sizeMode: SizeMode, isShown: Bool, hasViewport: Bool) -> TerminalRun {
        sizeMode.wantsPhone && isShown && hasViewport ? viewing : .idle
    }
}

enum TerminalRetryRun: Equatable {
    case idle
    case scheduled(attempt: Int, opens: UInt64, delay: Duration)
}

struct TerminalAutoRetry: Equatable {
    static let defaultDelays: [Duration] = [
        .milliseconds(500),
        .seconds(1),
        .seconds(2),
    ]

    let delays: [Duration]
    private(set) var attempts: Int = 0

    init(delays: [Duration] = TerminalAutoRetry.defaultDelays) {
        precondition(!delays.isEmpty, "auto-retry delays must not be empty")
        precondition(delays.allSatisfy { $0 > .zero }, "auto-retry delays must be positive")
        self.delays = delays
    }

    var maxAttempts: Int { delays.count }

    var canRetry: Bool { attempts < delays.count }

    func run(
        viewing: TerminalRun,
        seeing: Seeing,
        isShowing: Bool,
        hasRoute: Bool
    ) -> TerminalRetryRun {
        assert(attempts >= 0)
        assert(attempts <= delays.count)
        guard case .running(let opens) = viewing else { return .idle }
        guard !isShowing, hasRoute, seeing.isEnded, attempts < delays.count else {
            return .idle
        }
        let delay = delays[attempts]
        assert(delay > .zero)
        return .scheduled(attempt: attempts, opens: opens, delay: delay)
    }

    mutating func recordAttempt() -> Bool {
        assert(attempts >= 0)
        assert(attempts <= delays.count)
        guard attempts < delays.count else { return false }
        let before = attempts
        attempts += 1
        assert(attempts == before + 1)
        assert(attempts <= delays.count)
        return true
    }

    mutating func reset() {
        attempts = 0
    }
}

struct TerminalManualRetry: Equatable {
    private var activeAttempt: UInt64?
    private var nextAttempt: UInt64 = 0
    private var reopenedDuringAttempt = false
    private var lastReopenedRoute: At?

    var isRefreshing: Bool { activeAttempt != nil }

    mutating func begin(seeing: Seeing) -> UInt64? {
        if case .closed = seeing { return nil }
        guard activeAttempt == nil else { return nil }
        nextAttempt += 1
        activeAttempt = nextAttempt
        reopenedDuringAttempt = false
        lastReopenedRoute = nil
        return nextAttempt
    }

    mutating func shouldReopenForRoute(
        _ route: At, seeing: Seeing, isSceneActive: Bool
    ) -> Bool {
        if lastReopenedRoute == route {
            lastReopenedRoute = nil
            return false
        }
        lastReopenedRoute = nil
        guard isSceneActive, seeing.awaitsFrames else { return false }
        if activeAttempt != nil {
            reopenedDuringAttempt = true
        }
        return true
    }

    mutating func noteRouteLost() {
        lastReopenedRoute = nil
    }

    mutating func finish(
        attempt: UInt64,
        isViewing: Bool,
        seeing: Seeing,
        reachedRoute: At?
    ) -> Bool {
        guard activeAttempt == attempt else { return false }
        let alreadyReopened = reopenedDuringAttempt
        activeAttempt = nil
        reopenedDuringAttempt = false
        if case .closed = seeing { return false }
        guard isViewing, !alreadyReopened else { return false }
        lastReopenedRoute = reachedRoute
        return true
    }

    mutating func cancel() {
        activeAttempt = nil
        reopenedDuringAttempt = false
        lastReopenedRoute = nil
    }
}

enum Seeing {
    case opening
    case shown(TerminalGridStore, through: TerminalView)
    case paused(TerminalGridStore)
    case reopening(TerminalGridStore)
    case closed
    case ended(String, last: TerminalGridStore?)

    var store: TerminalGridStore? {
        switch self {
        case .shown(let store, _), .paused(let store), .reopening(let store): store
        case .ended(_, let last): last
        case .opening, .closed: nil
        }
    }

    var isEnded: Bool {
        if case .ended = self { true } else { false }
    }

    var awaitsFrames: Bool {
        switch self {
        case .opening, .paused, .reopening, .ended: true
        case .shown, .closed: false
        }
    }

    var resumed: Seeing {
        switch self {
        case .paused(let store): .reopening(store)
        case .opening, .shown, .reopening, .closed, .ended: self
        }
    }

    var retrying: Seeing {
        switch self {
        case .closed: .closed
        case .shown(let store, _), .paused(let store), .reopening(let store), .ended(_, let store?):
            .reopening(store)
        case .opening, .ended(_, nil):
            .opening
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

    func shown(_ grid: TerminalGrid, through view: TerminalView) -> Seeing? {
        switch self {
        case .shown(let store, let shownBy) where shownBy === view:
            store.replace(with: grid)
            return nil
        case .shown(let store, _), .paused(let store), .reopening(let store), .ended(_, let store?):
            store.replace(with: grid)
            return .shown(store, through: view)
        case .opening, .ended(_, nil):
            return .shown(TerminalGridStore(grid), through: view)
        case .closed:
            preconditionFailure("terminal grid arrived after the terminal closed")
        }
    }

    func apply(_ delta: GridDelta, from view: TerminalView) {
        guard case .shown(let store, let shownBy) = self, shownBy === view else {
            preconditionFailure("terminal delta arrived before a shown grid from this view")
        }
        store.apply(delta)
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

    func ended(_ end: HoldEnd) -> (mode: SizeMode, failure: String?) {
        switch end {
        case .takenBack: (.takenBack, nil)
        case .unsupported: (.unsupported, nil)
        case .closed: (.dropped, nil)
        case .released: (self, nil)
        case .lost(let why), .refused(let why): (.dropped, why)
        }
    }
}
