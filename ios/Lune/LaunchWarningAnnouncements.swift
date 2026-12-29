import Foundation
import LunePhone
import SwiftUI

extension Spoken {
    static func launchWarning(on machine: String, text: String) -> Spoken {
        let machine = machine.trimmingCharacters(in: .whitespacesAndNewlines)
        precondition(!machine.isEmpty, "machine name must not be empty")
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty {
            return Spoken("Launch warning on \(machine)")
        }
        return Spoken("Launch warning on \(machine): \(trimmed)")
    }
}

struct LaunchWarningTracker: Equatable {
    static let machinesMax = 272
    static let warningsPerMachineMax = 16
    static let warningsMax = machinesMax * warningsPerMachineMax
    static let scopesMax = machinesMax

    private struct Scope: Hashable, Comparable {
        let machine: String
        let pid: UInt32

        static func < (lhs: Scope, rhs: Scope) -> Bool {
            (lhs.machine, lhs.pid) < (rhs.machine, rhs.pid)
        }
    }

    private struct ValidWarning {
        let scope: Scope
        let id: LaunchWarningID
        let text: String

        init?(_ warning: LaunchWarning) {
            let machine = warning.machine.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !machine.isEmpty, warning.pid > 0, warning.number > 0 else {
                return nil
            }
            self.scope = Scope(machine: machine, pid: warning.pid)
            self.id = warning.identity
            self.text = warning.text
        }
    }

    private var seen: [Scope: UInt64] = [:]

    init(_ warnings: [LaunchWarning]) {
        let batchMax = Self.collectBatchMax(warnings)
        merge(batchMax)
        assert(seen.count <= Self.scopesMax)
    }

    mutating func heard(
        _ warnings: [LaunchWarning],
        only: String? = nil,
        dismissed: Set<LaunchWarningID> = []
    ) -> [Spoken] {
        if let only {
            precondition(
                !only.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                "machine filter must not be empty"
            )
        }
        let bounded = warnings.prefix(Self.warningsMax)
        var batchSeen: Set<LaunchWarningID> = []
        var batchMax: [Scope: UInt64] = [:]
        var news: [Spoken] = []
        for warning in bounded {
            guard let valid = ValidWarning(warning) else { continue }
            let dedupeKey = LaunchWarningID(
                machine: valid.scope.machine,
                pid: valid.scope.pid,
                number: valid.id.number
            )
            guard batchSeen.insert(dedupeKey).inserted else { continue }
            let previous = seen[valid.scope] ?? 0
            batchMax[valid.scope] = max(batchMax[valid.scope] ?? 0, valid.id.number)
            guard valid.id.number > previous else { continue }
            guard Self.matchesFilter(valid.scope.machine, only: only) else { continue }
            guard !dismissed.contains(valid.id) else { continue }
            news.append(Spoken.launchWarning(on: valid.scope.machine, text: valid.text))
        }
        merge(batchMax)
        assert(seen.count <= Self.scopesMax)
        assert(news.count <= bounded.count)
        return news
    }

    private static func collectBatchMax(_ warnings: [LaunchWarning]) -> [Scope: UInt64] {
        let bounded = warnings.prefix(Self.warningsMax)
        var batchMax: [Scope: UInt64] = [:]
        for warning in bounded {
            guard let valid = ValidWarning(warning) else { continue }
            batchMax[valid.scope] = max(batchMax[valid.scope] ?? 0, valid.id.number)
        }
        return batchMax
    }

    private static func matchesFilter(_ machine: String, only: String?) -> Bool {
        guard let only else { return true }
        return machine == only
    }

    private mutating func merge(_ batchMax: [Scope: UInt64]) {
        guard !batchMax.isEmpty else { return }
        let batchMachines = Set(batchMax.keys.map(\.machine))
        seen = seen.filter { scope, _ in
            batchMax[scope] != nil || !batchMachines.contains(scope.machine)
        }
        for scope in batchMax.keys.sorted() {
            guard let number = batchMax[scope] else { continue }
            if let existing = seen[scope] {
                seen[scope] = max(existing, number)
                continue
            }
            if seen.count == Self.scopesMax {
                guard let evicted = seen.keys.lazy.filter({ batchMax[$0] == nil }).min() else {
                    break
                }
                seen.removeValue(forKey: evicted)
            }
            seen[scope] = number
        }
        assert(seen.count <= Self.scopesMax)
    }
}

private struct LaunchWarningsAnnouncement: ViewModifier {
    let warnings: [LaunchWarning]
    let only: String?
    let dismissed: Set<LaunchWarningID>
    let surface: AnnouncementSurface
    @Environment(AnnouncementBus.self) private var announcements
    @State private var fallbackSurface = UUID()
    @State private var tracker = LaunchWarningTracker([])

    private var activeSurface: UUID { surface.resolved(fallback: fallbackSurface) }

    func body(content: Content) -> some View {
        content
            .onAppear {
                tracker = LaunchWarningTracker(warnings)
                if surface.managesLifecycle {
                    announcements.uncover(activeSurface)
                }
            }
            .onDisappear {
                if surface.managesLifecycle {
                    announcements.close(activeSurface)
                }
            }
            .onChange(of: warnings) { _, now in
                let news = tracker.heard(now, only: only, dismissed: dismissed)
                guard announcements.isFrontmost(activeSurface) else { return }
                for spoken in news {
                    announcements.post(spoken, on: activeSurface)
                }
            }
    }
}

extension View {
    func announceLaunchWarnings(
        _ warnings: [LaunchWarning],
        only: String? = nil,
        dismissed: Set<LaunchWarningID> = [],
        surface: AnnouncementSurface = .owned()
    ) -> some View {
        modifier(
            LaunchWarningsAnnouncement(
                warnings: warnings,
                only: only,
                dismissed: dismissed,
                surface: surface
            )
        )
    }
}
