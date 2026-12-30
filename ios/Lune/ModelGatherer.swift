import Foundation

nonisolated private enum GatherResult<Output: Sendable>: Sendable {
    case unchanged
    case changed(Output)
}

@MainActor
final class ModelGatherer<Input: Sendable, Output: Sendable> {
    private let window: Duration
    private let makeWork: (Input) -> @Sendable () -> GatherResult<Output>
    private let apply: (Output) -> Void
    private var generation: UInt64 = 0
    private var pendingCoalesce: Task<Void, Never>?
    private var inFlight: Task<Void, Never>?

    init(
        window: Duration = .milliseconds(75),
        compute: @escaping @Sendable (Input) -> Output,
        isEqual: @escaping @Sendable (Output, Output) -> Bool,
        current: @escaping () -> Output,
        apply: @escaping (Output) -> Void
    ) {
        self.window = window
        self.makeWork = { input in
            let baseline = current()
            return {
                let output = compute(input)
                return isEqual(baseline, output) ? .unchanged : .changed(output)
            }
        }
        self.apply = apply
    }

    init<Baseline: Sendable>(
        window: Duration = .milliseconds(75),
        current: @escaping () -> Baseline,
        produce: @escaping @Sendable (Input, Baseline) -> Output?,
        apply: @escaping (Output) -> Void
    ) {
        self.window = window
        self.makeWork = { input in
            let baseline = current()
            return {
                if let output = produce(input, baseline) {
                    return .changed(output)
                }
                return .unchanged
            }
        }
        self.apply = apply
    }

    func schedule(snapshot: @escaping () -> Input) {
        guard pendingCoalesce == nil else { return }
        let delay = window
        pendingCoalesce = Task { @MainActor [weak self] in
            try? await Task.sleep(for: delay)
            while !Task.isCancelled, let active = self?.inFlight {
                await active.value
            }
            guard let self, !Task.isCancelled else { return }
            assert(self.inFlight == nil)
            self.pendingCoalesce = nil
            self.launch(snapshot())
        }
    }

    func runNow(_ snapshot: Input) {
        pendingCoalesce?.cancel()
        pendingCoalesce = nil
        launch(snapshot)
    }

    func cancel() {
        generation += 1
        pendingCoalesce?.cancel()
        pendingCoalesce = nil
        inFlight?.cancel()
        inFlight = nil
    }

    func waitForIdle() async {
        while pendingCoalesce != nil || inFlight != nil {
            if let coalesce = pendingCoalesce {
                await coalesce.value
            }
            if let active = inFlight {
                await active.value
            }
        }
    }

    private func launch(_ snapshot: Input) {
        generation += 1
        let targetGeneration = generation
        let work = makeWork(snapshot)
        inFlight?.cancel()
        inFlight = Task { @MainActor [weak self] in
            let detached = Task.detached(priority: .userInitiated) {
                work()
            }
            let result = await detached.value
            guard let self else { return }
            guard targetGeneration == self.generation else { return }
            self.inFlight = nil
            if case .changed(let output) = result {
                self.apply(output)
            }
        }
    }
}
