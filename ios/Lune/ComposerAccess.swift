import LunePhone

enum ComposerQueue: Equatable {
    case none
    case full
    case open
}

enum ComposerAccess: Equatable {
    case locked
    case draftOnly
    case queueOnly
    case full

    init(busy: Bool, reach: MachineReach?, queue: ComposerQueue = .none) {
        if busy {
            switch queue {
            case .none: self = .locked
            case .full: self = .draftOnly
            case .open: self = reach?.isReached == true ? .queueOnly : .draftOnly
            }
        } else if let reach, reach.isReached {
            self = .full
        } else {
            self = .draftOnly
        }
    }

    var canSend: Bool { self == .full }
    var canQueue: Bool { self == .queueOnly }
    var canSubmit: Bool { canSend || canQueue }
    var canDictate: Bool { self != .locked }
}
