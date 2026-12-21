import LunePhone
import SwiftUI

struct WorkView: View {
    let machine: String
    let project: Project
    @Environment(Luned.self) private var luned
    @Environment(\.dismiss) private var dismiss
    @State private var listing: Listing?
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
        guard let listing, listing.hasSelectableItems else { return nil }
        return listing.filtered(by: searchText)?.searchSpoken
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
                } else if let filtered = current.filtered(by: searchText) {
                    if case .filtered(let query) = filtered.mode, !filtered.hasMatches {
                        Section {
                            ContentUnavailableView.search(text: query)
                        }
                    } else {
                        issuesSection(
                            filtered.issues,
                            isFiltering: filtered.isFiltering,
                            current: current
                        )
                        pullsSection(
                            filtered.pulls,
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
        _ open: Issues,
        isFiltering: Bool,
        current: Listing
    ) -> some View {
        Section("Issues") {
            switch open {
            case .open(let shown, let more):
                ForEach(shown, id: \.number) { issue in
                    Marking(
                        label: issue.number.label(),
                        title: issue.title,
                        subtitle: nil,
                        badges: issue.badges,
                        isMarked: current.isSelected(issue: issue.number),
                        toggle: { _ = listing?.toggle(issue: issue.number) }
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
        _ shownPulls: [LunePhone.Pull],
        morePulls: Bool,
        isFiltering: Bool,
        current: Listing
    ) -> some View {
        Section("Pull requests") {
            ForEach(shownPulls, id: \.number) { pull in
                let author = pull.author.map { " by \($0)" } ?? ""
                Marking(
                    label: pull.number.label(),
                    title: pull.title,
                    subtitle: "\(pull.branch)\(author)",
                    badges: pull.badges,
                    isMarked: current.isSelected(pull: pull.number),
                    toggle: { _ = listing?.toggle(pull: pull.number) }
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

private struct BadgeWrapLayout: Layout {
    let spacing: CGFloat

    init(spacing: CGFloat) {
        precondition(spacing >= 0, "badge wrap spacing must be non-negative")
        self.spacing = spacing
    }

    func sizeThatFits(
        proposal: ProposedViewSize,
        subviews: Subviews,
        cache: inout ()
    ) -> CGSize {
        let arranged = arrange(subviews: subviews, proposedWidth: proposal.width)
        assert(arranged.size.width >= 0, "badge wrap width must be non-negative")
        assert(arranged.size.height >= 0, "badge wrap height must be non-negative")
        return arranged.size
    }

    func placeSubviews(
        in bounds: CGRect,
        proposal: ProposedViewSize,
        subviews: Subviews,
        cache: inout ()
    ) {
        let arranged = arrange(subviews: subviews, proposedWidth: bounds.width)
        assert(arranged.frames.count == subviews.count, "every badge must receive a frame")
        for (subview, frame) in zip(subviews, arranged.frames) {
            subview.place(
                at: CGPoint(x: bounds.minX + frame.minX, y: bounds.minY + frame.minY),
                proposal: ProposedViewSize(frame.size)
            )
        }
    }

    private func arrange(
        subviews: Subviews,
        proposedWidth: CGFloat?
    ) -> (frames: [CGRect], size: CGSize) {
        let maxWidth = proposedWidth ?? .infinity
        let itemProposal = ProposedViewSize(width: proposedWidth, height: nil)
        var frames: [CGRect] = []
        frames.reserveCapacity(subviews.count)
        var lineWidth: CGFloat = 0
        var lineHeight: CGFloat = 0
        var totalHeight: CGFloat = 0
        var maxLineWidth: CGFloat = 0

        for subview in subviews {
            let size = subview.sizeThatFits(itemProposal)
            if lineWidth > 0, lineWidth + spacing + size.width > maxWidth {
                totalHeight += lineHeight + spacing
                maxLineWidth = max(maxLineWidth, lineWidth)
                lineWidth = 0
                lineHeight = 0
            }
            let originX = lineWidth == 0 ? 0 : lineWidth + spacing
            frames.append(CGRect(origin: CGPoint(x: originX, y: totalHeight), size: size))
            lineWidth = originX + size.width
            lineHeight = max(lineHeight, size.height)
        }
        maxLineWidth = max(maxLineWidth, lineWidth)
        totalHeight += lineHeight
        let width = proposedWidth.map { min(maxLineWidth, $0) } ?? maxLineWidth
        return (frames, CGSize(width: max(0, width), height: max(0, totalHeight)))
    }
}
