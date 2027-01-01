import LunePhone
import SwiftUI

struct WorkView: View {
    let machine: String
    let project: Project
    @Environment(Luned.self) private var luned
    @Environment(AnnouncementBus.self) private var announcements
    @Environment(\.dismiss) private var dismiss
    @State private var listing: Listing?
    @State private var request = WorkRequest.due
    @State private var retryAttempt: UUID?
    @State private var refreshingHost = false
    @State private var hostRefreshAttempt: UUID?
    @State private var sensory = SensoryCue()
    @State private var tackling: Marked?
    @State private var surface = UUID()

    private var hostReachability: WorkReachability {
        WorkReachability(machine: machine, in: luned.machineReaches)
    }

    private var visibleError: String? { hostReachability.visibleError(request.failure) }
    private var hasSelectableItems: Bool { listing?.hasSelectableItems == true }

    private var searchAnnouncement: Spoken? {
        guard hasSelectableItems else { return nil }
        return listing?.shown?.searchSpoken
    }

    private var searchText: Binding<String> {
        Binding(get: { listing?.query ?? "" }, set: { listing?.query = $0 })
    }

    var body: some View {
        content
            .navigationTitle("Tackle")
            .navigationBarTitleDisplayMode(.inline)
            .searchableWhen(
                hasSelectableItems,
                text: searchText,
                prompt: "Filter issues and pull requests"
            )
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                if (listing?.selectedCount ?? 0) > 0 {
                    ToolbarItem(placement: .topBarTrailing) {
                        Button("Clear") {
                            sensory.fire(.selection)
                            listing?.clear()
                        }
                    }
                }
            }
            .offlineHostBannerInset(
                away: hostReachability.away,
                switchAction: nil,
                retry: { luned.refresh(via: $0) },
                refresh: {
                    if hostReachability.isReached {
                        await reload()
                    } else {
                        request = .due
                        await refreshHost()
                    }
                }
            )
            .safeAreaInset(edge: .bottom) {
                if hasSelectableItems {
                    let selectedCount = listing?.selectedCount ?? 0
                    TackleBar(
                        selectedCount: selectedCount,
                        isEnabled: hostReachability.canTackle(selectedCount: selectedCount)
                    ) {
                        guard hostReachability.canTackle(selectedCount: selectedCount),
                            let marked = listing?.marked
                        else { return }
                        sensory.fire(.impact(weight: .light))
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
            .sensoryCue(sensory)
            .announceReachability(of: hostReachability.reach, surface: surface)
            .announce(
                hostReachability.unavailableState == .removed
                    ? Spoken("\(machine) is unavailable", .high) : nil,
                surface: surface
            )
            .announce(
                hostReachability.busyAnnouncement(
                    for: request, hasListing: listing != nil, isRefreshingHost: refreshingHost),
                settles: AnnouncementBus.busySettle,
                surface: surface
            )
            .announce(searchAnnouncement, settles: AnnouncementBus.searchSettle, surface: surface)
            .task(id: hostReachability.isReached) { [isReached = hostReachability.isReached] in
                guard isReached else {
                    request = request.disconnected
                    return
                }
                if request.needsLoad { await load() }
            }
            .task(id: retryAttempt) {
                guard let attempt = retryAttempt else { return }
                await performLoad(attempt: attempt)
            }
            .task(id: hostRefreshAttempt) {
                guard let attempt = hostRefreshAttempt, refreshingHost else { return }
                defer {
                    if hostRefreshAttempt == attempt {
                        refreshingHost = false
                    }
                }
                await luned.refresh()
            }
    }

    @ViewBuilder
    private var content: some View {
        MoonList {
            if let failed = visibleError {
                Section {
                    ErrorNotice(
                        failed,
                        retry: startRetry,
                        retryStatus: hostReachability.retryStatus(isLoading: request.isLoading)
                    )
                }
            } else if !request.isLoading,
                let unavailable = hostReachability.placeholder(hasListing: listing != nil)
            {
                Section {
                    WorkUnavailableNotice(
                        machine: machine,
                        state: unavailable,
                        isRefreshing: refreshingHost,
                        refresh: startHostRefresh
                    )
                }
            }
            if let current = listing {
                if !current.hasSelectableItems {
                    Section {
                        emptyState(for: current.listed)
                    }
                } else if let filtered = current.shown {
                    if case .filtered(let query) = filtered.mode, !filtered.hasMatches {
                        Section {
                            ContentUnavailableView.search(text: query)
                        }
                    } else {
                        if filtered.showsIssuesSection {
                            issuesSection(
                                filtered.issues, isFiltering: filtered.isFiltering, current: current
                            )
                        }
                        if filtered.showsPullsSection {
                            pullsSection(
                                filtered.pulls, morePulls: filtered.morePulls,
                                isFiltering: filtered.isFiltering, current: current)
                        }
                    }
                }
            } else if request.isLoading, hostReachability.isReached, visibleError == nil {
                LabeledProgressView("Loading issues and pull requests")
            }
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
}

extension WorkView {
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

    private func reload() async {
        guard !request.isLoading else { return }
        await load()
    }

    private func startRetry() {
        guard hostReachability.retryStatus(isLoading: request.isLoading) == .ready else { return }
        let attempt = UUID()
        request = request.starting(attempt)
        sensory.fire(.impact(weight: .light))
        retryAttempt = attempt
    }

    private func startHostRefresh() {
        guard !refreshingHost else { return }
        let attempt = UUID()
        refreshingHost = true
        hostRefreshAttempt = attempt
        sensory.fire(.impact(weight: .light))
    }

    private func refreshHost() async {
        guard !refreshingHost else { return }
        refreshingHost = true
        defer { refreshingHost = false }
        await luned.refresh()
    }

    private func load() async {
        let attempt = UUID()
        request = request.starting(attempt)
        await performLoad(attempt: attempt)
    }

    private func performLoad(attempt: UUID) async {
        guard request.awaits(attempt) else { return }
        do {
            let listed = try await luned.work(on: machine, project: project.tag.id)
            guard request.awaits(attempt) else { return }
            listing = Listing(listed, keeping: listing)
            apply(hostReachability.resolveLoadSuccess(from: request))
        } catch {
            guard request.awaits(attempt) else { return }
            let cancelled = Task.isCancelled || error is CancellationError
            apply(
                hostReachability.resolveLoadFailure(
                    from: request,
                    reason: reason(error),
                    cancelled: cancelled
                )
            )
        }
    }

    private func apply(_ outcome: WorkLoadOutcome) {
        request = outcome.request
        if let announcement = outcome.announcement {
            announcements.post(announcement, on: surface)
        }
    }
}

extension View {
    @ViewBuilder
    fileprivate func searchableWhen(
        _ enabled: Bool, text: Binding<String>, prompt: String
    ) -> some View {
        if enabled { searchable(text: text, prompt: prompt) } else { self }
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
                                WorkBadgeChip(badge: badge)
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
