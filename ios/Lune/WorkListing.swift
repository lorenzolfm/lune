import Foundation
import LunePhone

private let workSearchTermsMax = 64

enum WorkFilterMode: Equatable {
    case unfiltered
    case filtered(query: String)
}

struct PreparedIssue {
    let issue: LunePhone.Issue
    let rawID: UInt32
    let label: String
    let badges: [WorkBadge]
    let searchFields: [String]

    init(_ issue: LunePhone.Issue) {
        let rawID = issue.number.raw()
        let label = issue.number.label()
        self.issue = issue
        self.rawID = rawID
        self.label = label
        self.badges = issue.badges
        self.searchFields = [label, String(rawID), issue.title] + issue.labels
    }

    func matches(terms: [Substring]) -> Bool {
        precondition(!terms.isEmpty, "issue matching requires at least one search term")
        return terms.allSatisfy { term in
            searchFields.contains { $0.localizedCaseInsensitiveContains(term) }
        }
    }
}

struct PreparedPull {
    let pull: LunePhone.Pull
    let rawID: UInt32
    let label: String
    let subtitle: String
    let badges: [WorkBadge]
    let searchFields: [String]

    init(_ pull: LunePhone.Pull) {
        let rawID = pull.number.raw()
        let label = pull.number.label()
        let authorSuffix = pull.author.map { " by \($0)" } ?? ""
        var fields = [label, String(rawID), pull.title, pull.branch]
        if let author = pull.author {
            fields.append(author)
        }
        if pull.mergeability == .conflicting {
            fields.append("conflicts")
        }
        if pull.draft {
            fields.append("draft")
        }
        self.pull = pull
        self.rawID = rawID
        self.label = label
        self.subtitle = "\(pull.branch)\(authorSuffix)"
        self.badges = pull.badges
        self.searchFields = fields
    }

    func matches(terms: [Substring]) -> Bool {
        precondition(!terms.isEmpty, "pull request matching requires at least one search term")
        return terms.allSatisfy { term in
            searchFields.contains { $0.localizedCaseInsensitiveContains(term) }
        }
    }
}

enum PreparedIssues {
    case open(issues: [PreparedIssue], more: Bool)
    case off
}

private struct PreparedWork {
    let issues: PreparedIssues
    let pulls: [PreparedPull]
    let morePulls: Bool
    let issueIDs: Set<UInt32>
    let pullIDs: Set<UInt32>
}

struct FilteredWork {
    let preparedIssues: PreparedIssues
    let preparedPulls: [PreparedPull]
    let morePulls: Bool
    let mode: WorkFilterMode

    init(
        preparedIssues: PreparedIssues,
        preparedPulls: [PreparedPull],
        morePulls: Bool,
        mode: WorkFilterMode
    ) {
        self.preparedIssues = preparedIssues
        self.preparedPulls = preparedPulls
        self.morePulls = morePulls
        self.mode = mode
    }

    init(
        issues: Issues,
        pulls: [LunePhone.Pull],
        morePulls: Bool,
        mode: WorkFilterMode
    ) {
        self.preparedIssues =
            switch issues {
            case .open(let shown, let more):
                .open(issues: shown.map(PreparedIssue.init), more: more)
            case .off:
                .off
            }
        self.preparedPulls = pulls.map(PreparedPull.init)
        self.morePulls = morePulls
        self.mode = mode
    }

    var issues: Issues {
        switch preparedIssues {
        case .open(let shown, let more):
            .open(issues: shown.map(\.issue), more: more)
        case .off:
            .off
        }
    }

    var pulls: [LunePhone.Pull] {
        preparedPulls.map(\.pull)
    }

    var isFiltering: Bool {
        if case .filtered = mode { true } else { false }
    }

    var query: String? {
        if case .filtered(let query) = mode { query } else { nil }
    }

    var hasMatches: Bool {
        let hasMatchingIssues =
            if case .open(let shown, _) = preparedIssues {
                !shown.isEmpty
            } else {
                false
            }
        return hasMatchingIssues || !preparedPulls.isEmpty
    }
}

struct Listing {
    let listed: Listed
    private let prepared: PreparedWork?
    private let validIssueIDs: Set<UInt32>
    private let validPullIDs: Set<UInt32>
    private var selectedIssueIDs: Set<UInt32>
    private var selectedPullIDs: Set<UInt32>

    init(_ listed: Listed, keeping kept: Listing?) {
        self.listed = listed
        let built = Self.prepare(listed)
        self.prepared = built
        self.validIssueIDs = built?.issueIDs ?? []
        self.validPullIDs = built?.pullIDs ?? []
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

    private static func prepare(_ listed: Listed) -> PreparedWork? {
        guard case .work(let open, let pulls, let morePulls) = listed else {
            return nil
        }
        let preparedIssues: PreparedIssues
        let issueIDs: Set<UInt32>
        switch open {
        case .open(let shown, let more):
            let items = shown.map(PreparedIssue.init)
            preparedIssues = .open(issues: items, more: more)
            issueIDs = Set(items.map(\.rawID))
        case .off:
            preparedIssues = .off
            issueIDs = []
        }
        let preparedPulls = pulls.map(PreparedPull.init)
        let pullIDs = Set(preparedPulls.map(\.rawID))
        return PreparedWork(
            issues: preparedIssues,
            pulls: preparedPulls,
            morePulls: morePulls,
            issueIDs: issueIDs,
            pullIDs: pullIDs
        )
    }

    var selectedCount: Int { selectedIssueIDs.count + selectedPullIDs.count }

    var hasSelectableItems: Bool {
        !validIssueIDs.isEmpty || !validPullIDs.isEmpty
    }

    func isSelected(issue: IssueNumber) -> Bool {
        isSelected(issueID: issue.raw())
    }

    func isSelected(issueID: UInt32) -> Bool {
        selectedIssueIDs.contains(issueID)
    }

    func isSelected(pull: PullNumber) -> Bool {
        isSelected(pullID: pull.raw())
    }

    func isSelected(pullID: UInt32) -> Bool {
        selectedPullIDs.contains(pullID)
    }

    @discardableResult
    mutating func toggle(issue: IssueNumber) -> Bool {
        toggle(issueID: issue.raw())
    }

    @discardableResult
    mutating func toggle(issueID: UInt32) -> Bool {
        guard validIssueIDs.contains(issueID) else { return false }
        if selectedIssueIDs.remove(issueID) == nil {
            selectedIssueIDs.insert(issueID)
        }
        assert(
            selectedIssueIDs.isSubset(of: validIssueIDs),
            "selected issues must exist in the listing"
        )
        return true
    }

    @discardableResult
    mutating func toggle(pull: PullNumber) -> Bool {
        toggle(pullID: pull.raw())
    }

    @discardableResult
    mutating func toggle(pullID: UInt32) -> Bool {
        guard validPullIDs.contains(pullID) else { return false }
        if selectedPullIDs.remove(pullID) == nil {
            selectedPullIDs.insert(pullID)
        }
        assert(
            selectedPullIDs.isSubset(of: validPullIDs),
            "selected pull requests must exist in the listing"
        )
        return true
    }

    var marked: Marked? {
        guard selectedCount > 0 else { return nil }
        guard let prepared else {
            assertionFailure("unhosted listing must not have selected items")
            return nil
        }
        let markedIssues: [IssueNumber]
        if case .open(let shownIssues, _) = prepared.issues {
            var seenIssues: Set<UInt32> = []
            markedIssues =
                shownIssues
                .compactMap { item -> (raw: UInt32, number: IssueNumber)? in
                    guard selectedIssueIDs.contains(item.rawID),
                        seenIssues.insert(item.rawID).inserted
                    else {
                        return nil
                    }
                    return (item.rawID, item.issue.number)
                }
                .sorted { $0.raw < $1.raw }
                .map(\.number)
        } else {
            markedIssues = []
        }
        var seenPulls: Set<UInt32> = []
        let markedPulls =
            prepared.pulls
            .compactMap { item -> (raw: UInt32, number: PullNumber)? in
                guard selectedPullIDs.contains(item.rawID),
                    seenPulls.insert(item.rawID).inserted
                else {
                    return nil
                }
                return (item.rawID, item.pull.number)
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
        guard let prepared else { return nil }
        guard let parsed = searchQuery(from: query) else {
            return FilteredWork(
                preparedIssues: prepared.issues,
                preparedPulls: prepared.pulls,
                morePulls: prepared.morePulls,
                mode: .unfiltered
            )
        }
        let filteredIssues: PreparedIssues =
            switch prepared.issues {
            case .open(let shown, _):
                .open(issues: shown.filter { $0.matches(terms: parsed.terms) }, more: false)
            case .off:
                .off
            }
        let filteredPulls = prepared.pulls.filter { $0.matches(terms: parsed.terms) }
        if case .open(let shown, _) = prepared.issues, case .open(let matched, _) = filteredIssues {
            assert(matched.count <= shown.count, "filtered issues cannot exceed open issues")
        }
        assert(
            filteredPulls.count <= prepared.pulls.count,
            "filtered pulls cannot exceed open pulls"
        )
        return FilteredWork(
            preparedIssues: filteredIssues,
            preparedPulls: filteredPulls,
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

extension Issues {
    var isOff: Bool {
        if case .off = self { true } else { false }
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
