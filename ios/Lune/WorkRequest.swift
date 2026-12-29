import Foundation

enum WorkRequest: Equatable {
    case due
    case loading(UUID, previousFailure: String? = nil)
    case settled
    case failed(String)

    var isLoading: Bool { if case .loading = self { true } else { false } }

    var isRetrying: Bool {
        if case .loading(_, previousFailure: .some) = self { true } else { false }
    }

    var failure: String? {
        switch self {
        case .failed(let why): why
        case .loading(_, let previousFailure): previousFailure
        case .due, .settled: nil
        }
    }

    var settledFailure: String? {
        if case .failed(let why) = self { why } else { nil }
    }

    var needsLoad: Bool { self != .settled }

    var disconnected: WorkRequest { needsLoad ? .due : .settled }

    var cancelled: WorkRequest {
        if let previousFailure = failure { .failed(previousFailure) } else { .due }
    }

    func starting(_ attempt: UUID) -> WorkRequest {
        .loading(attempt, previousFailure: failure)
    }

    func awaits(_ attempt: UUID) -> Bool {
        if case .loading(let current, _) = self { current == attempt } else { false }
    }
}
