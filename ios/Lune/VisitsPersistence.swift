import Dispatch
import Foundation
import LunePhone

@MainActor
final class VisitsPersistence {
    nonisolated static let visitsKey = "visits"

    private let delay: Duration
    private let queue: DispatchQueue
    private let write: @Sendable (Visits) -> Void
    private var pending: Visits?
    private var debounceTask: Task<Void, Never>?

    init(
        delay: Duration = .milliseconds(500),
        queue: DispatchQueue = DispatchQueue(label: "com.lorenzolfm.lune.visits", qos: .utility),
        write: @escaping @Sendable (Visits) -> Void = VisitsPersistence.standardWrite
    ) {
        self.delay = delay
        self.queue = queue
        self.write = write
    }

    func schedule(_ visits: Visits) {
        pending = visits
        debounceTask?.cancel()
        let sleepDuration = delay
        debounceTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: sleepDuration)
            guard let self, !Task.isCancelled else { return }
            self.debounceTask = nil
            guard let latest = self.pending else { return }
            self.pending = nil
            let writer = self.write
            self.queue.async {
                writer(latest)
            }
        }
    }

    func flush() {
        debounceTask?.cancel()
        debounceTask = nil
        let latest = pending
        pending = nil
        let writer = write
        queue.sync {
            if let latest { writer(latest) }
        }
    }

    nonisolated static func load(from defaults: UserDefaults = .standard) -> Visits {
        Visits.kept(
            visits: (defaults.array(forKey: visitsKey) ?? []).compactMap(visit(kept:)))
    }

    nonisolated private static func standardWrite(_ visits: Visits) {
        UserDefaults.standard.set(visits.listed().map(kept(visit:)), forKey: visitsKey)
    }
}

nonisolated func kept(visit: Visit) -> [String: Any] {
    ["machine": visit.machine, "terminal": visit.terminal, "at": visit.at]
}

nonisolated func visit(kept: Any) -> Visit? {
    guard let kept = kept as? [String: Any], let machine = kept["machine"] as? String,
        let terminal = kept["terminal"] as? String, let seen = kept["at"] as? Date
    else { return nil }
    return Visit(machine: machine, terminal: terminal, at: seen)
}
