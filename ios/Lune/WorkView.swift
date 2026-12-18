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

    private enum Request {
        case idle
        case loading
        case failed(String)

        var failure: String? { if case .failed(let why) = self { why } else { nil } }
    }

    var body: some View {
        MoonList {
            if case .failed(let failed) = request {
                Section {
                    ErrorNotice(failed, retry: { Task { await load() } })
                }
            }
            switch listing?.listed {
            case .work(let open, let shownPulls, let morePulls)?:
                Section("Issues") {
                    switch open {
                    case .open(let shown, let more):
                        ForEach(shown, id: \.number) { issue in
                            Marking(
                                number: issue.number,
                                title: issue.title,
                                subtitle: nil,
                                badges: issue.badges,
                                marked: marks(\.issues)
                            )
                        }
                        if shown.isEmpty {
                            Text("No open issues").foregroundStyle(Palette.mute)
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
                Section("Pull requests") {
                    ForEach(shownPulls, id: \.number) { pull in
                        let author = pull.author.map { " by \($0)" } ?? ""
                        Marking(
                            number: pull.number,
                            title: pull.title,
                            subtitle: "\(pull.branch)\(author)",
                            badges: pull.badges,
                            marked: marks(\.pulls)
                        )
                    }
                    if shownPulls.isEmpty {
                        Text("No open pull requests").foregroundStyle(Palette.mute)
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
            case .unhosted?:
                Text("\(project.tag.name) has no repository on GitHub")
                    .foregroundStyle(Palette.mute)
            case nil:
                if case .loading = request {
                    LabeledProgressView("Loading issues and pull requests")
                }
            }
        }
        .navigationTitle("Tackle")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .cancellationAction) {
                Button("Cancel") { dismiss() }
            }
        }
        .safeAreaInset(edge: .bottom) {
            TackleBar(selectedCount: listing?.selectedCount ?? 0) {
                guard let marked = listing?.marked else { return }
                tackling = marked
            }
        }
        .navigationDestination(item: $tackling) { marked in
            AskView(
                place: AskPlace(
                    machine: machine, target: .folder(project.dir), title: project.tag.name),
                opening: .tackle(marked: marked, asked: marked.asked))
        }
        .announce(request.failure.map(Spoken.error))
        .refreshable { await load() }
        .task { await load() }
    }

    private func marks<Number: Hashable>(
        _ kind: WritableKeyPath<Listing, Set<Number>>
    ) -> Binding<Set<Number>> {
        Binding(
            get: { listing?[keyPath: kind] ?? [] },
            set: { listing?[keyPath: kind] = $0 })
    }

    private func load() async {
        if case .loading = request { return }
        request = .loading
        do {
            let listed = try await luned.work(on: machine, project: project.tag.id)
            listing = Listing(listed, keeping: listing)
            request = .idle
        } catch {
            request = .failed(reason(error))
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

private struct Listing {
    let listed: Listed
    var issues: Set<IssueNumber>
    var pulls: Set<PullNumber>

    init(_ listed: Listed, keeping kept: Listing?) {
        self.listed = listed
        issues = (kept?.issues ?? []).intersection(listed.issueNumbers)
        pulls = (kept?.pulls ?? []).intersection(listed.pullNumbers)
    }

    var selectedCount: Int { issues.count + pulls.count }

    var marked: Marked? {
        guard selectedCount > 0 else { return nil }
        return Marked(
            issues: issues.sorted { $0.raw() < $1.raw() },
            pulls: pulls.sorted { $0.raw() < $1.raw() })
    }
}

private protocol WorkItemNumber: Hashable {
    func label() -> String
}

extension IssueNumber: WorkItemNumber {}
extension PullNumber: WorkItemNumber {}

extension Marked {
    fileprivate var asked: String {
        precondition(!issues.isEmpty || !pulls.isEmpty, "tackle requires at least one item")
        let named = issues.map { $0.label() } + pulls.map { $0.label() }
        return "Tackle \(named.joined(separator: ", "))"
    }
}

extension Listed {
    fileprivate var issueNumbers: Set<IssueNumber> {
        guard case .work(.open(let shown, _), _, _) = self else { return [] }
        return Set(shown.map(\.number))
    }

    fileprivate var pullNumbers: Set<PullNumber> {
        guard case .work(_, let shown, _) = self else { return [] }
        return Set(shown.map(\.number))
    }
}

private enum WorkBadgeTone {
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

private struct WorkBadge: Identifiable {
    let id: String
    let text: String
    let tone: WorkBadgeTone
}

extension Issue {
    fileprivate var badges: [WorkBadge] {
        labels.enumerated().map { index, label in
            WorkBadge(id: "label-\(index)-\(label)", text: label, tone: .label)
        }
    }
}

extension LunePhone.Pull {
    fileprivate var badges: [WorkBadge] {
        var result: [WorkBadge] = []
        if mergeability == .conflicting {
            result.append(WorkBadge(id: "conflict", text: "conflicts", tone: .conflict))
        }
        if draft {
            result.append(WorkBadge(id: "draft", text: "draft", tone: .draft))
        }
        return result
    }
}

private struct Marking<Number: WorkItemNumber>: View {
    let number: Number
    let title: String
    let subtitle: String?
    let badges: [WorkBadge]
    @Binding var marked: Set<Number>

    var body: some View {
        let isMarked = marked.contains(number)
        Button {
            marked.formSymmetricDifference([number])
        } label: {
            HStack(alignment: .top, spacing: 12) {
                Image(systemName: isMarked ? "checkmark.circle.fill" : "circle")
                    .foregroundStyle(isMarked ? Palette.accent : Palette.mute)
                    .accessibilityHidden(true)
                    .padding(.top, 2)
                VStack(alignment: .leading, spacing: 6) {
                    ViewThatFits(in: .horizontal) {
                        HStack(alignment: .firstTextBaseline, spacing: 6) {
                            numberLabel
                            titleText
                        }
                        VStack(alignment: .leading, spacing: 2) {
                            numberLabel
                            titleText
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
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

    private var numberLabel: some View {
        Text(number.label())
            .font(.subheadline.monospaced())
            .foregroundStyle(Palette.mute)
            .adaptiveLineLimit(1)
    }

    private var titleText: some View {
        Text(title)
            .foregroundStyle(Palette.text)
            .multilineTextAlignment(.leading)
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
