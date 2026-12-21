import Foundation
import LunePhone
import SwiftUI

struct WorkSelection<IssueID: Hashable, PullID: Hashable>: Equatable {
    var issues: Set<IssueID> = []
    var pulls: Set<PullID> = []

    var selectedCount: Int { issues.count + pulls.count }

    mutating func clear() {
        issues.removeAll()
        pulls.removeAll()
    }

    func intersecting(
        issues validIssues: Set<IssueID>,
        pulls validPulls: Set<PullID>
    ) -> Self {
        Self(
            issues: issues.isEmpty ? [] : issues.intersection(validIssues),
            pulls: pulls.isEmpty ? [] : pulls.intersection(validPulls)
        )
    }
}

struct FilteredWork {
    let issues: Issues
    let pulls: [LunePhone.Pull]
    let morePulls: Bool
    let isFiltering: Bool

    var hasMatches: Bool {
        let hasMatchingIssues =
            if case .open(let shown, _) = issues {
                !shown.isEmpty
            } else {
                false
            }
        return hasMatchingIssues || !pulls.isEmpty
    }
}

struct Listing {
    let listed: Listed
    var selection: WorkSelection<IssueNumber, PullNumber>

    var issues: Set<IssueNumber> {
        get { selection.issues }
        set { selection.issues = newValue }
    }

    var pulls: Set<PullNumber> {
        get { selection.pulls }
        set { selection.pulls = newValue }
    }

    init(_ listed: Listed, keeping kept: Listing?) {
        self.listed = listed
        if let kept, kept.selectedCount > 0 {
            selection = kept.selection.intersecting(
                issues: listed.issueNumbers,
                pulls: listed.pullNumbers
            )
        } else {
            selection = WorkSelection()
        }
    }

    var selectedCount: Int { selection.selectedCount }

    var hasSelectableItems: Bool {
        guard case .work(let open, let pulls, _) = listed else { return false }
        let hasIssues =
            if case .open(let shown, _) = open {
                !shown.isEmpty
            } else {
                false
            }
        return hasIssues || !pulls.isEmpty
    }

    var marked: Marked? {
        guard selectedCount > 0 else { return nil }
        return Marked(
            issues: issues.sorted { $0.raw() < $1.raw() },
            pulls: pulls.sorted { $0.raw() < $1.raw() })
    }

    mutating func clear() {
        selection.clear()
    }

    func filtered(by query: String) -> FilteredWork? {
        guard case .work(let open, let pulls, let morePulls) = listed else { return nil }
        let terms = searchTerms(from: query)
        guard !terms.isEmpty else {
            return FilteredWork(
                issues: open,
                pulls: pulls,
                morePulls: morePulls,
                isFiltering: false
            )
        }
        let filteredIssues: Issues =
            switch open {
            case .open(let shown, let more):
                .open(issues: shown.filter { $0.matches(terms: terms) }, more: more)
            case .off:
                .off
            }
        let filteredPulls = pulls.filter { $0.matches(terms: terms) }
        return FilteredWork(
            issues: filteredIssues,
            pulls: filteredPulls,
            morePulls: morePulls,
            isFiltering: true
        )
    }
}

protocol WorkItemNumber: Hashable {
    func label() -> String
}

extension IssueNumber: WorkItemNumber {}
extension PullNumber: WorkItemNumber {}

extension Marked {
    var asked: String {
        precondition(!issues.isEmpty || !pulls.isEmpty, "tackle requires at least one item")
        let named = issues.map { $0.label() } + pulls.map { $0.label() }
        return "Tackle \(named.joined(separator: ", "))"
    }
}

extension Listed {
    var issueNumbers: Set<IssueNumber> {
        guard case .work(.open(let shown, _), _, _) = self else { return [] }
        return Set(shown.map(\.number))
    }

    var pullNumbers: Set<PullNumber> {
        guard case .work(_, let shown, _) = self else { return [] }
        return Set(shown.map(\.number))
    }
}

extension Issues {
    var isOff: Bool {
        if case .off = self { true } else { false }
    }
}

enum WorkBadgeTone {
    case conflict
    case draft
    case label

    var foreground: Color {
        switch self {
        case .conflict: Palette.red
        case .draft: Palette.yellow
        case .label: Palette.textOnLifted
        }
    }

    var background: Color {
        switch self {
        case .conflict: Palette.red.opacity(0.16)
        case .draft: Palette.yellow.opacity(0.16)
        case .label: Palette.lifted
        }
    }
}

struct WorkBadge: Identifiable {
    let id: String
    let text: String
    let tone: WorkBadgeTone
}

extension Issue {
    var badges: [WorkBadge] {
        labels.enumerated().map { index, label in
            WorkBadge(id: "label-\(index)-\(label)", text: label, tone: .label)
        }
    }

    func matches(terms: [Substring]) -> Bool {
        let fields = [number.label(), String(number.raw()), title] + labels
        return terms.allSatisfy { term in
            fields.contains { $0.localizedCaseInsensitiveContains(term) }
        }
    }
}

extension LunePhone.Pull {
    var badges: [WorkBadge] {
        var result: [WorkBadge] = []
        if mergeability == .conflicting {
            result.append(WorkBadge(id: "conflict", text: "conflicts", tone: .conflict))
        }
        if draft {
            result.append(WorkBadge(id: "draft", text: "draft", tone: .draft))
        }
        return result
    }

    func matches(terms: [Substring]) -> Bool {
        var fields = [number.label(), String(number.raw()), title, branch]
        if let author {
            fields.append(author)
        }
        fields.append(contentsOf: badges.map(\.text))
        return terms.allSatisfy { term in
            fields.contains { $0.localizedCaseInsensitiveContains(term) }
        }
    }
}

private func searchTerms(from query: String) -> [Substring] {
    query.trimmingCharacters(in: .whitespacesAndNewlines).split(whereSeparator: \.isWhitespace)
}
