import Foundation
import LunePhone
import SwiftUI

private let workSearchTermsMax = 64

struct WorkReachability: Equatable {
    let reach: MachineReach?

    init(machine: String, in machines: [MachineReach]) {
        precondition(!machine.isEmpty, "machine name must not be empty")
        self.reach = machines.first { $0.name == machine }
    }

    init(reach: MachineReach?) {
        self.reach = reach
    }

    var isReached: Bool {
        reach?.isReached ?? false
    }

    var away: AwayMachine? {
        reach?.away
    }

    func shouldAutoLoad(hasListing: Bool, hasFailure: Bool) -> Bool {
        isReached && (!hasListing || hasFailure)
    }

    func visibleError(_ failure: String?) -> String? {
        guard away == nil else { return nil }
        return failure
    }

    func canTackle(selectedCount: Int) -> Bool {
        Self.canTackle(selectedCount: selectedCount, isReached: isReached)
    }

    static func canTackle(selectedCount: Int, isReached: Bool) -> Bool {
        precondition(selectedCount >= 0, "selected count must be non-negative")
        return isReached && selectedCount > 0
    }
}

enum WorkFilterMode: Equatable {
    case unfiltered
    case filtered(query: String)
}

struct FilteredWork {
    let issues: Issues
    let pulls: [LunePhone.Pull]
    let morePulls: Bool
    let mode: WorkFilterMode

    var isFiltering: Bool {
        if case .filtered = mode { true } else { false }
    }

    var query: String? {
        if case .filtered(let query) = mode { query } else { nil }
    }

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
    private var selectedIssueIDs: Set<UInt32>
    private var selectedPullIDs: Set<UInt32>

    init(_ listed: Listed, keeping kept: Listing?) {
        self.listed = listed
        let validIssueIDs = listed.issueIDs
        let validPullIDs = listed.pullIDs
        if let kept, kept.selectedCount > 0 {
            selectedIssueIDs =
                kept.selectedIssueIDs.isEmpty
                ? [] : kept.selectedIssueIDs.intersection(validIssueIDs)
            selectedPullIDs =
                kept.selectedPullIDs.isEmpty
                ? [] : kept.selectedPullIDs.intersection(validPullIDs)
        } else {
            selectedIssueIDs = []
            selectedPullIDs = []
        }
        assert(
            selectedIssueIDs.isSubset(of: validIssueIDs),
            "selected issues must exist in the listing"
        )
        assert(
            selectedPullIDs.isSubset(of: validPullIDs),
            "selected pull requests must exist in the listing"
        )
        if !hasSelectableItems {
            assert(selectedCount == 0, "an empty listing must not hold selections")
        }
    }

    var selectedCount: Int { selectedIssueIDs.count + selectedPullIDs.count }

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

    func isSelected(issue: IssueNumber) -> Bool {
        selectedIssueIDs.contains(issue.raw())
    }

    func isSelected(pull: PullNumber) -> Bool {
        selectedPullIDs.contains(pull.raw())
    }

    @discardableResult
    mutating func toggle(issue: IssueNumber) -> Bool {
        let id = issue.raw()
        guard listed.containsIssue(id) else { return false }
        if selectedIssueIDs.remove(id) == nil {
            selectedIssueIDs.insert(id)
        }
        assert(
            selectedIssueIDs.isSubset(of: listed.issueIDs),
            "selected issues must exist in the listing"
        )
        return true
    }

    @discardableResult
    mutating func toggle(pull: PullNumber) -> Bool {
        let id = pull.raw()
        guard listed.containsPull(id) else { return false }
        if selectedPullIDs.remove(id) == nil {
            selectedPullIDs.insert(id)
        }
        assert(
            selectedPullIDs.isSubset(of: listed.pullIDs),
            "selected pull requests must exist in the listing"
        )
        return true
    }

    var marked: Marked? {
        guard selectedCount > 0 else { return nil }
        guard case .work(let open, let shownPulls, _) = listed else {
            assertionFailure("unhosted listing must not have selected items")
            return nil
        }
        let markedIssues: [IssueNumber]
        if case .open(let shownIssues, _) = open {
            var seenIssues: Set<UInt32> = []
            markedIssues =
                shownIssues
                .compactMap { issue -> (raw: UInt32, number: IssueNumber)? in
                    let raw = issue.number.raw()
                    guard selectedIssueIDs.contains(raw), seenIssues.insert(raw).inserted else {
                        return nil
                    }
                    return (raw, issue.number)
                }
                .sorted { $0.raw < $1.raw }
                .map(\.number)
        } else {
            markedIssues = []
        }
        var seenPulls: Set<UInt32> = []
        let markedPulls =
            shownPulls
            .compactMap { pull -> (raw: UInt32, number: PullNumber)? in
                let raw = pull.number.raw()
                guard selectedPullIDs.contains(raw), seenPulls.insert(raw).inserted else {
                    return nil
                }
                return (raw, pull.number)
            }
            .sorted { $0.raw < $1.raw }
            .map(\.number)
        assert(
            markedIssues.count == selectedIssueIDs.count,
            "every selected issue must resolve in the listing"
        )
        assert(
            markedPulls.count == selectedPullIDs.count,
            "every selected pull request must resolve in the listing"
        )
        assert(
            !markedIssues.isEmpty || !markedPulls.isEmpty,
            "non-empty selection must produce a non-empty marked payload"
        )
        return Marked(issues: markedIssues, pulls: markedPulls)
    }

    mutating func clear() {
        selectedIssueIDs.removeAll()
        selectedPullIDs.removeAll()
        assert(selectedCount == 0, "clear must remove every selection")
        assert(marked == nil, "cleared listing must have no marked items")
    }

    func filtered(by query: String) -> FilteredWork? {
        guard case .work(let open, let pulls, let morePulls) = listed else { return nil }
        guard let parsed = searchQuery(from: query) else {
            return FilteredWork(
                issues: open,
                pulls: pulls,
                morePulls: morePulls,
                mode: .unfiltered
            )
        }
        let filteredIssues: Issues =
            switch open {
            case .open(let shown, _):
                .open(issues: shown.filter { $0.matches(terms: parsed.terms) }, more: false)
            case .off:
                .off
            }
        let filteredPulls = pulls.filter { $0.matches(terms: parsed.terms) }
        if case .open(let shown, _) = open, case .open(let matched, _) = filteredIssues {
            assert(matched.count <= shown.count, "filtered issues cannot exceed open issues")
        }
        assert(filteredPulls.count <= pulls.count, "filtered pulls cannot exceed open pulls")
        return FilteredWork(
            issues: filteredIssues,
            pulls: filteredPulls,
            morePulls: false,
            mode: .filtered(query: parsed.trimmed)
        )
    }
}

extension Marked {
    var asked: String {
        precondition(!issues.isEmpty || !pulls.isEmpty, "tackle requires at least one item")
        let named = issues.map { $0.label() } + pulls.map { $0.label() }
        return "Tackle \(named.joined(separator: ", "))"
    }
}

extension Listed {
    var issueIDs: Set<UInt32> {
        guard case .work(.open(let shown, _), _, _) = self else { return [] }
        return Set(shown.map { $0.number.raw() })
    }

    var pullIDs: Set<UInt32> {
        guard case .work(_, let shown, _) = self else { return [] }
        return Set(shown.map { $0.number.raw() })
    }

    func containsIssue(_ raw: UInt32) -> Bool {
        guard case .work(.open(let shown, _), _, _) = self else { return false }
        return shown.contains { $0.number.raw() == raw }
    }

    func containsPull(_ raw: UInt32) -> Bool {
        guard case .work(_, let shown, _) = self else { return false }
        return shown.contains { $0.number.raw() == raw }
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
        precondition(!terms.isEmpty, "issue matching requires at least one search term")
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
        precondition(!terms.isEmpty, "pull request matching requires at least one search term")
        var fields = [number.label(), String(number.raw()), title, branch]
        if let author {
            fields.append(author)
        }
        if mergeability == .conflicting {
            fields.append("conflicts")
        }
        if draft {
            fields.append("draft")
        }
        return terms.allSatisfy { term in
            fields.contains { $0.localizedCaseInsensitiveContains(term) }
        }
    }
}

private func searchQuery(from raw: String) -> (trimmed: String, terms: [Substring])? {
    guard let start = raw.firstIndex(where: { !$0.isWhitespace }),
        let last = raw.lastIndex(where: { !$0.isWhitespace })
    else { return nil }
    let trimmed = raw[start...last]
    let terms = trimmed.split(
        maxSplits: workSearchTermsMax,
        omittingEmptySubsequences: true,
        whereSeparator: \.isWhitespace
    )
    assert(!trimmed.isEmpty, "non-empty span must produce a non-empty trimmed query")
    assert(!terms.isEmpty, "trimmed query must yield at least one term")
    assert(terms.count <= workSearchTermsMax + 1, "search terms must stay bounded")
    assert(terms.allSatisfy { !$0.isEmpty }, "search terms must be non-empty")
    return (String(trimmed), terms)
}
