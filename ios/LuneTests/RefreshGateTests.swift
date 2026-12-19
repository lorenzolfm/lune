import Testing

@testable import Lune

@MainActor
struct RefreshGateTests {
    @Test func completesWhenAllHostsReport() async {
        let gate = RefreshGate()
        let task = Task { await gate.wait(for: [1, 2], timeout: .seconds(10)) }
        await waitUntil(gate, isPending: true)

        gate.complete(99)
        #expect(gate.isPending)
        gate.complete(1)
        #expect(gate.isPending)
        gate.complete(1)
        #expect(gate.isPending)
        gate.complete(2)
        #expect(!gate.isPending)
        await task.value
    }

    @Test func cancellationEndsTheWaitAndAllowsFollowUpRefresh() async {
        let gate = RefreshGate()
        let first = Task { await gate.wait(for: [1], timeout: .seconds(10)) }
        await waitUntil(gate, isPending: true)

        first.cancel()
        await waitUntil(gate, isPending: false)
        await first.value

        await expectARefreshWaits(on: gate)
    }

    @Test func aLateCancellationLeavesTheNextRefreshWaiting() async {
        let gate = RefreshGate()
        let first = Task { await gate.wait(for: [1], timeout: .seconds(10)) }
        await waitUntil(gate, isPending: true)

        first.cancel()
        gate.complete(1)
        #expect(!gate.isPending)
        let afterTheCancellation = Task {
            #expect(gate.isPending)
            gate.complete(2)
            #expect(!gate.isPending)
        }
        await gate.wait(for: [2], timeout: .seconds(10))
        await afterTheCancellation.value
        await first.value
    }

    @Test func timeoutResolvesStalledRefreshAndAllowsFollowUpRefresh() async {
        let gate = RefreshGate()
        let timeout: Duration = .milliseconds(30)
        let waited = await ContinuousClock().measure {
            await gate.wait(for: [1], timeout: timeout)
        }
        #expect(waited >= timeout)
        #expect(!gate.isPending)

        await expectARefreshWaits(on: gate)
    }

    @Test func finishResumesOnceAndIgnoresDuplicateCalls() async {
        let gate = RefreshGate()
        let task = Task { await gate.wait(for: [1, 2], timeout: .seconds(10)) }
        await waitUntil(gate, isPending: true)

        gate.finish()
        #expect(!gate.isPending)
        gate.finish()
        gate.complete(1)
        await task.value

        await expectARefreshWaits(on: gate)
    }

    @Test func reentrantWaitReturnsImmediatelyWithoutDisplacingActiveRefresh() async {
        let gate = RefreshGate()
        let first = Task { await gate.wait(for: [1], timeout: .seconds(10)) }
        await waitUntil(gate, isPending: true)

        await gate.wait(for: [2], timeout: .seconds(10))
        #expect(gate.isPending)
        gate.complete(2)
        #expect(gate.isPending)

        gate.complete(1)
        #expect(!gate.isPending)
        await first.value
    }

    @Test func preCancelledTaskReturnsImmediately() async {
        let gate = RefreshGate()
        let task = Task {
            withUnsafeCurrentTask { $0?.cancel() }
            await gate.wait(for: [1], timeout: .seconds(10))
        }
        await task.value
        #expect(!gate.isPending)
    }

    private func expectARefreshWaits(on gate: RefreshGate) async {
        let refresh = Task { await gate.wait(for: [7], timeout: .seconds(10)) }
        await waitUntil(gate, isPending: true)
        gate.complete(7)
        #expect(!gate.isPending)
        await refresh.value
    }

    private func waitUntil(_ gate: RefreshGate, isPending: Bool) async {
        for _ in 0..<100 where gate.isPending != isPending {
            await Task.yield()
        }
        #expect(gate.isPending == isPending)
    }
}
