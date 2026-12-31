import Foundation
import LunePhone
import Testing

@testable import Lune

nonisolated final class QueueGatedAsking: Asking, @unchecked Sendable {
    private enum State {
        case idle
        case waiting(CheckedContinuation<Void, Error>)
        case arrived
        case streaming(CheckedContinuation<Step?, Error>)
        case stopped
    }

    private let state = LockedBox<State>(.idle)

    init() {
        super.init(noHandle: .init())
    }

    required init(unsafeFromHandle handle: UInt64) {
        super.init(unsafeFromHandle: handle)
    }

    var isWaiting: Bool {
        state.withLock {
            if case .waiting = $0 { true } else { false }
        }
    }

    var isStreaming: Bool {
        state.withLock {
            if case .streaming = $0 { true } else { false }
        }
    }

    func finishArrival() {
        let waiter = state.withLock { current -> CheckedContinuation<Void, Error>? in
            guard case .waiting(let continuation) = current else { return nil }
            current = .arrived
            return continuation
        }
        waiter?.resume()
    }

    func finishStream() {
        let waiter = state.withLock { current -> CheckedContinuation<Step?, Error>? in
            switch current {
            case .streaming(let continuation):
                current = .stopped
                return continuation
            case .arrived, .idle, .stopped:
                current = .stopped
                return nil
            case .waiting:
                preconditionFailure("cannot finish stream while awaiting arrival")
            }
        }
        waiter?.resume(returning: nil)
    }

    func failStream(_ error: Error) {
        let waiter = state.withLock { current -> CheckedContinuation<Step?, Error>? in
            switch current {
            case .streaming(let continuation):
                current = .stopped
                return continuation
            case .arrived, .idle, .stopped:
                current = .stopped
                return nil
            case .waiting:
                preconditionFailure("cannot fail stream while awaiting arrival")
            }
        }
        waiter?.resume(throwing: error)
    }

    override func arrived() async throws {
        try await withCheckedThrowingContinuation { continuation in
            let alreadyStopped = state.withLock { current -> Bool in
                switch current {
                case .idle:
                    current = .waiting(continuation)
                    return false
                case .stopped:
                    return true
                case .waiting, .arrived, .streaming:
                    preconditionFailure("gated asking can only await arrival once")
                }
            }
            if alreadyStopped {
                continuation.resume(throwing: CancellationError())
            }
        }
    }

    override func next() async throws -> Step? {
        try await withCheckedThrowingContinuation { continuation in
            let finishImmediately = state.withLock { current -> Bool in
                switch current {
                case .arrived:
                    current = .streaming(continuation)
                    return false
                case .stopped:
                    return true
                case .idle, .waiting, .streaming:
                    preconditionFailure("gated asking can only stream once after arrival")
                }
            }
            if finishImmediately {
                continuation.resume(returning: nil)
            }
        }
    }

    override func stop() {
        enum ResumeTarget {
            case none
            case arrival(CheckedContinuation<Void, Error>)
            case stream(CheckedContinuation<Step?, Error>)
        }
        let target = state.withLock { current -> ResumeTarget in
            switch current {
            case .waiting(let continuation):
                current = .stopped
                return .arrival(continuation)
            case .streaming(let continuation):
                current = .stopped
                return .stream(continuation)
            case .idle, .arrived, .stopped:
                current = .stopped
                return .none
            }
        }
        switch target {
        case .none:
            break
        case .arrival(let continuation):
            continuation.resume(throwing: CancellationError())
        case .stream(let continuation):
            continuation.resume(throwing: CancellationError())
        }
    }
}

private let queueWaitsMax = 200

@MainActor
func waitForQueue(_ condition: () -> Bool) async throws {
    for _ in 0..<queueWaitsMax where !condition() {
        try await Task.sleep(for: .milliseconds(5))
    }
    try #require(condition())
}
