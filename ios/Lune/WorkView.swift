import LunePhone
import SwiftUI

struct WorkView: View {
    let machine: String
    let project: Project
    @Environment(Luned.self) private var luned
    @Environment(\.dismiss) private var dismiss
    @State private var listing: Listing?
    @State private var filteredWork: FilteredWork?
    @State private var request = Request.idle
    @State private var tackling: Marked?
    @State private var searchText = ""

    private enum Request {
        case idle
        case loading
        case failed(String)

        var isLoading: Bool { if case .loading = self { true } else { false } }
        var failure: String? { if case .failed(let why) = self { why } else { nil } }
    }

    private var hasSelectableItems: Bool {
        listing?.hasSelectableItems == true
    }

    private var searchAnnouncement: Spoken? {
        guard hasSelectableItems else { return nil }
        return filteredWork?.searchSpoken
    }

    var body: some View {
        content
            .navigationTitle("Tackle")
            .navigationBarTitleDisplayMode(.inline)
            .searchableWhen(
                hasSelectableItems,
                text: $searchText,
                prompt: "Filter issues and pull requests"
            )
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                if (listing?.selectedCount ?? 0) > 0 {
                    ToolbarItem(placement: .topBarTrailing) {
                        Button("Clear") { listing?.clear() }
                    }
                }
            }
            .safeAreaInset(edge: .bottom) {
                if hasSelectableItems {
                    TackleBar(selectedCount: listing?.selectedCount ?? 0) {
                        guard let marked = listing?.marked else { return }
                        tackling = marked
                    }
                }
            }
            .navigationDestination(item: $tackling) { marked in
                AskView(
                    place: AskPlace(
                        machine: machine, target: .folder(project.dir), title: project.tag.name),
                    opening: .tackle(marked: marked, asked: marked.asked),
                    onDismissSheet: { dismiss() }
                )
            }
            .announce(request.failure.map(Spoken.error))
            .announce(
                listing == nil && request.isLoading
                    ? Spoken("Loading issues and pull requests", .low) : nil,
                settles: AnnouncementBus.busySettle
            )
            .announce(searchAnnouncement, settles: AnnouncementBus.searchSettle)
            .onChange(of: searchText) { _, next in
                if let listing, listing.hasSelectableItems {
                    filteredWork = listing.filtered(by: next)
                } else {
                    filteredWork = nil
                }
            }
            .refreshable { await load() }
            .task { await load() }
    }

    @ViewBuilder
    private var content: some View {
        MoonList {
            if case .failed(let failed) = request {
                Section {
                    ErrorNotice(failed, retry: { Task { await load() } })
                }
            }
            if let current = listing {
                if !current.hasSelectableItems {
                    Section {
                        emptyState(for: current.listed)
                    }
                } else if let filtered = filteredWork {
                    if case .filtered(let query) = filtered.mode, !filtered.hasMatches {
                        Section {
                            ContentUnavailableView.search(text: query)
                        }
                    } else {
                        issuesSection(
                            filtered.preparedIssues,
                            isFiltering: filtered.isFiltering,
                            current: current
                        )
                        pullsSection(
                            filtered.preparedPulls,
                            morePulls: filtered.morePulls,
                            isFiltering: filtered.isFiltering,
                            current: current
                        )
                    }
                }
            } else if case .loading = request {
                LabeledProgressView("Loading issues and pull requests")
            }
        }
    }

    private func emptyState(for listed: Listed) -> some View {
        switch listed {
        case .unhosted:
            return ContentUnavailableView(
                "No GitHub repository",
                systemImage: "folder.badge.questionmark",
                description: Text("\(project.tag.name) has no repository on GitHub.")
            )
        case .work(let open, let pulls, _):
            if case .open(let shown, _) = open {
                assert(shown.isEmpty, "empty state must not render with open issues")
            }
            assert(pulls.isEmpty, "empty state must not render with open pull requests")
            return ContentUnavailableView(
                "No open work",
                systemImage: "checkmark.circle",
                description: Text(
                    open.isOff
                        ? "Issues are turned off and there are no open pull requests."
                        : "There are no open issues or pull requests in \(project.tag.name)."
                )
            )
        }
    }

    private func issuesSection(
        _ open: PreparedIssues,
        isFiltering: Bool,
        current: Listing
    ) -> some View {
        Section("Issues") {
            switch open {
            case .open(let shown, let more):
                ForEach(shown, id: \.rawID) { item in
                    Marking(
                        label: item.label,
                        title: item.issue.title,
                        subtitle: nil,
                        badges: item.badges,
                        isMarked: current.isSelected(issueID: item.rawID),
                        toggle: { _ = listing?.toggle(issueID: item.rawID) }
                    )
                }
                if shown.isEmpty {
                    Text(isFiltering ? "No matching issues" : "No open issues")
                        .foregroundStyle(Palette.mute)
                }
                if more {
                    Text(
                        shown.count == 1
                            ? "Showing 1 open issue; more are on GitHub."
                            : "Showing \(shown.count) open issues; more are on GitHub."
                    )
                    .font(.caption)
                    .foregroundStyle(Palette.mute)
                }
            case .off:
                Text("The repository has issues off").foregroundStyle(Palette.mute)
            }
        }
    }

    private func pullsSection(
        _ shownPulls: [PreparedPull],
        morePulls: Bool,
        isFiltering: Bool,
        current: Listing
    ) -> some View {
        Section("Pull requests") {
            ForEach(shownPulls, id: \.rawID) { item in
                Marking(
                    label: item.label,
                    title: item.pull.title,
                    subtitle: item.subtitle,
                    badges: item.badges,
                    isMarked: current.isSelected(pullID: item.rawID),
                    toggle: { _ = listing?.toggle(pullID: item.rawID) }
                )
            }
            if shownPulls.isEmpty {
                Text(isFiltering ? "No matching pull requests" : "No open pull requests")
                    .foregroundStyle(Palette.mute)
            }
            if morePulls {
                Text(
                    shownPulls.count == 1
                        ? "Showing 1 open pull request; more are on GitHub."
                        : "Showing \(shownPulls.count) open pull requests; more are on GitHub."
                )
                .font(.caption)
                .foregroundStyle(Palette.mute)
            }
        }
    }

    private func load() async {
        if case .loading = request { return }
        request = .loading
        do {
            let listed = try await luned.work(on: machine, project: project.tag.id)
            guard !Task.isCancelled else {
                request = .idle
                return
            }
            let updated = Listing(listed, keeping: listing)
            listing = updated
            if !updated.hasSelectableItems {
                searchText = ""
                filteredWork = nil
            } else {
                filteredWork = updated.filtered(by: searchText)
            }
            request = .idle
        } catch {
            guard !Task.isCancelled, !(error is CancellationError) else {
                request = .idle
                return
            }
            request = .failed(reason(error))
        }
    }
}

extension View {
    @ViewBuilder
    fileprivate func searchableWhen(
        _ enabled: Bool,
        text: Binding<String>,
        prompt: String
    ) -> some View {
        if enabled {
            searchable(text: text, prompt: prompt)
        } else {
            self
        }
    }
}

private struct TackleBar: View {
    let selectedCount: Int
    let action: () -> Void

    init(selectedCount: Int, action: @escaping () -> Void) {
        precondition(selectedCount >= 0, "selected count must be non-negative")
        self.selectedCount = selectedCount
        self.action = action
    }

    var body: some View {
        VStack(spacing: 0) {
            Button(action: action) {
                Text(selectedCount > 0 ? "Tackle (\(selectedCount))" : "Tackle")
                    .font(.headline)
                    .frame(maxWidth: .infinity)
                    .touchTarget()
            }
            .prominentAction()
            .disabled(selectedCount == 0)
            .padding()
        }
        .background(Palette.surface)
    }
}

private struct Marking: View {
    let label: String
    let title: String
    let subtitle: String?
    let badges: [WorkBadge]
    let isMarked: Bool
    let toggle: () -> Void

    var body: some View {
        Button(action: toggle) {
            HStack(alignment: .top, spacing: 12) {
                Image(systemName: isMarked ? "checkmark.circle.fill" : "circle")
                    .foregroundStyle(isMarked ? Palette.accent : Palette.mute)
                    .accessibilityHidden(true)
                    .padding(.top, 2)
                VStack(alignment: .leading, spacing: 6) {
                    AdaptiveStack(alignment: .firstTextBaseline, spacing: 6) {
                        Text(label)
                            .font(.subheadline.monospaced())
                            .foregroundStyle(Palette.mute)
                            .adaptiveLineLimit(1)
                        Text(title)
                            .foregroundStyle(Palette.text)
                            .multilineTextAlignment(.leading)
                    }
                    if let subtitle, !subtitle.isEmpty {
                        Text(subtitle)
                            .font(.caption)
                            .foregroundStyle(Palette.mute)
                    }
                    if !badges.isEmpty {
                        BadgeWrapLayout(spacing: 6) {
                            ForEach(badges) { badge in
                                Text(badge.text)
                                    .font(.caption2.weight(.semibold))
                                    .padding(.horizontal, 8)
                                    .padding(.vertical, 3)
                                    .foregroundStyle(badge.tone.foreground)
                                    .background(badge.tone.background, in: Capsule())
                            }
                        }
                    }
                }
                Spacer(minLength: 0)
            }
            .frame(minHeight: 44)
            .contentShape(Rectangle())
        }
        .accessibilitySelected(isMarked)
        .foregroundStyle(.primary)
        .sensoryFeedback(.selection, trigger: isMarked)
    }
}
