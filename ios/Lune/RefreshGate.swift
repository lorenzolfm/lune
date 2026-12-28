nonisolated enum HostRefreshOutcome: Equatable, Sendable {
    case settled
    case aborted
}

final class RefreshGate {
    private struct Pending {
        let token: UInt64
        var remaining: Set<UInt64>
        let completion: CheckedContinuation<Void, Never>
        let timeout: Task<Void, Never>
    }

    private var lastToken: UInt64 = 0
    private var pending: Pending?

    var isPending: Bool { pending != nil }

    func wait(for remaining: Set<UInt64>, timeout: Duration) async {
        guard pending == nil, !remaining.isEmpty else { return }
        lastToken += 1
        let token = lastToken
        await withTaskCancellationHandler {
            await withCheckedContinuation { completion in
                guard !Task.isCancelled else {
                    completion.resume()
                    return
                }
                precondition(pending == nil)
                let timeoutTask = Task { [weak self] in
                    do {
                        try await Task.sleep(for: timeout)
                    } catch {
                        return
                    }
                    self?.finish(token: token)
                }
                pending = Pending(
                    token: token,
                    remaining: remaining,
                    completion: completion,
                    timeout: timeoutTask
                )
            }
        } onCancel: { [weak self] in
            Task { @MainActor in
                self?.finish(token: token)
            }
        }
    }

    func complete(_ id: UInt64) {
        guard var current = pending, current.remaining.remove(id) != nil else { return }
        if current.remaining.isEmpty {
            finish(token: current.token)
        } else {
            pending = current
        }
    }

    func finish() {
        guard let current = pending else { return }
        finish(token: current.token)
    }

    private func finish(token: UInt64) {
        guard let current = pending, current.token == token else { return }
        pending = nil
        current.timeout.cancel()
        current.completion.resume()
    }
}

final class HostRefreshGates {
    private var gates: [RefreshGate] = []

    func wait(for id: UInt64, timeout: Duration) async {
        let gate = RefreshGate()
        gates.append(gate)
        defer { gates.removeAll { $0 === gate } }
        await gate.wait(for: [id], timeout: timeout)
    }

    func complete(_ id: UInt64) {
        for gate in gates {
            gate.complete(id)
        }
    }

    func finish() {
        for gate in gates {
            gate.finish()
        }
    }
}
