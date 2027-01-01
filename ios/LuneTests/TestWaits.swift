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

    private struct Resumption {
        var unreturned: Set<UInt64>
        let allReturned: CheckedContinuation<Void, Never>
    }

    private var entries: [Entry] = []
    private var nextID: UInt64 = 0
    private var resumption: Resumption?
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
        precondition(resumption == nil, "test sleeps can only be resumed once at a time")
        let pending = entries
        entries.removeAll()
        guard !pending.isEmpty else { return }
        await withCheckedContinuation { allReturned in
            resumption = Resumption(
                unreturned: Set(pending.map(\.id)), allReturned: allReturned)
            for entry in pending {
                entry.continuation.resume()
            }
        }
    }

    private func returned(id: UInt64) {
        resumption?.unreturned.remove(id)
        guard let resumption, resumption.unreturned.isEmpty else { return }
        self.resumption = nil
        resumption.allReturned.resume()
    }

    private func cancel(id: UInt64) {
        guard let index = entries.firstIndex(where: { $0.id == id }) else { return }
        entries.remove(at: index).continuation.resume(throwing: CancellationError())
    }
}
