import Testing

@testable import Lune

private let waitMax = Duration.seconds(5)

@MainActor
func waitUntil(
    _ condition: () -> Bool,
    sourceLocation: SourceLocation = #_sourceLocation
) async {
    let deadline = ContinuousClock.now + waitMax
    while !condition(), ContinuousClock.now < deadline {
        await Task.yield()
    }
    #expect(condition(), sourceLocation: sourceLocation)
}

@MainActor
final class TestSleeps {
    private typealias Waiter = CheckedContinuation<Void, Error>

    private struct Entry {
        let id: UInt64
        let continuation: Waiter
    }

    private var entries: [Entry] = []
    private var nextID: UInt64 = 0
    private var resumed: Set<UInt64> = []
    private var allReturned: CheckedContinuation<Void, Never>?
    private(set) var durations: [Duration] = []

    func wait(for duration: Duration) async throws {
        durations.append(duration)
        try Task.checkCancellation()
        nextID &+= 1
        let id = nextID
        defer { returned(id: id) }
        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { (continuation: Waiter) in
                if Task.isCancelled {
                    continuation.resume(throwing: CancellationError())
                } else {
                    entries.append(Entry(id: id, continuation: continuation))
                }
            }
        } onCancel: {
            Task { @MainActor in
                self.cancel(id: id)
            }
        }
    }

    func resumeAll() async {
        precondition(allReturned == nil, "test sleeps can only be resumed once at a time")
        let pending = entries
        entries.removeAll()
        guard !pending.isEmpty else { return }
        resumed = Set(pending.map(\.id))
        await withCheckedContinuation { allReturned in
            self.allReturned = allReturned
            for entry in pending {
                entry.continuation.resume()
            }
        }
    }

    private func returned(id: UInt64) {
        guard resumed.remove(id) != nil, resumed.isEmpty else { return }
        allReturned?.resume()
        allReturned = nil
    }

    private func cancel(id: UInt64) {
        guard let index = entries.firstIndex(where: { $0.id == id }) else { return }
        entries.remove(at: index).continuation.resume(throwing: CancellationError())
    }
}
