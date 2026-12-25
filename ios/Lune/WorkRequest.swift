import Foundation

enum WorkRequest: Equatable {
    case due
    case loading(UUID)
    case settled
    case failed(String)

    var isLoading: Bool { if case .loading = self { true } else { false } }

    var failure: String? { if case .failed(let why) = self { why } else { nil } }

    var needsLoad: Bool { self != .settled }

    var disconnected: WorkRequest { needsLoad ? .due : .settled }

    func awaits(_ attempt: UUID) -> Bool { self == .loading(attempt) }
}
