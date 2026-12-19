import Dispatch
import Foundation
import LunePhone
import Testing

@testable import Lune

nonisolated func signalled(_ semaphore: DispatchSemaphore) async {
    await withCheckedContinuation { done in
        DispatchQueue.global().async {
            semaphore.wait()
            done.resume()
        }
    }
}

@MainActor
struct GatherAndVisitsTests {
    @Test func modelGathererAppliesAGatherSlowerThanTheWindowBeforeTheNextOne() async {
        let firstStarted = DispatchSemaphore(value: 0)
        let releaseFirst = DispatchSemaphore(value: 0)
        let running = LockedBox<Int>(0)
        let mostRunning = LockedBox<Int>(0)
        var current = ""
        var applied: [String] = []

        let gatherer = ModelGatherer<String, String>(
            window: .milliseconds(1),
            compute: { label in
                let now = running.withLock { count in
                    count += 1
                    return count
                }
                mostRunning.withLock { $0 = max($0, now) }
                if label == "first" {
                    firstStarted.signal()
                    releaseFirst.wait()
                }
                running.withLock { $0 -= 1 }
                return label
            },
            isEqual: ==,
            current: { current },
            apply: { next in
                current = next
                applied.append(next)
            })

        gatherer.schedule { "first" }
        await signalled(firstStarted)
        gatherer.schedule { "second" }
        try? await Task.sleep(for: .milliseconds(100))
        releaseFirst.signal()
        await gatherer.waitForIdle()

        #expect(applied == ["first", "second"])
        #expect(mostRunning.withLock { $0 } == 1)
    }

    @Test func flushWaitsForAVisitsWriteTheDebounceAlreadyQueued() async {
        let writeStarted = DispatchSemaphore(value: 0)
        let written = LockedBox<Bool>(false)
        let persistence = VisitsPersistence(
            delay: .milliseconds(1),
            write: { _ in
                writeStarted.signal()
                Thread.sleep(forTimeInterval: 0.2)
                written.withLock { $0 = true }
            })

        persistence.schedule(Visits.kept(visits: []))
        await signalled(writeStarted)
        persistence.flush()

        #expect(written.withLock { $0 })
    }
}
