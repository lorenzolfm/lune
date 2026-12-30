import Foundation

enum WorkRequest: Equatable {
    case due
    case loading(UUID)
    case retrying(UUID, previousFailure: String)
    case settled
    case failed(String)

    var isLoading: Bool {
        switch self {
        case .loading, .retrying: true
        case .due, .settled, .failed: false
        }
    }

    var isRetrying: Bool {
        if case .retrying = self { true } else { false }
    }

    var failure: String? {
        switch self {
        case .failed(let why), .retrying(_, let why): why
        case .due, .loading, .settled: nil
        }
    }

    var needsLoad: Bool { self != .settled }

    var disconnected: WorkRequest { needsLoad ? .due : .settled }

    var cancelled: WorkRequest {
        switch self {
        case .loading: .due
        case .retrying(_, let previousFailure): .failed(previousFailure)
        case .due, .settled, .failed: self
        }
    }

    func starting(_ attempt: UUID) -> WorkRequest {
        let next: WorkRequest =
            switch self {
            case .failed(let why), .retrying(_, let why):
                .retrying(attempt, previousFailure: why)
            case .due, .loading, .settled:
                .loading(attempt)
            }
        assert(next.awaits(attempt))
        assert(next.failure == failure)
        return next
    }

    func awaits(_ attempt: UUID) -> Bool {
        switch self {
        case .loading(let current), .retrying(let current, _): current == attempt
        case .due, .settled, .failed: false
        }
    }
}
