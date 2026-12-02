import LunePhone
import SwiftUI

struct WorkView: View {
    let machine: String
    let project: Project
    @Environment(Luned.self) private var luned
    @Environment(\.dismiss) private var dismiss
    @State private var listing: Listing?
    @State private var failed: String?
    @State private var tackling: Marked?

    var body: some View {
        MoonList {
            if let failed {
                Text(failed).foregroundStyle(Palette.red)
            }
            switch listing?.listed {
            case .work(let open, let shownPulls, let morePulls)?:
                Section("Issues") {
                    switch open {
                    case .open(let shown, let more):
                        ForEach(shown, id: \.number) { issue in
                            Marking(
                                kind: .issue, number: issue.number, title: issue.title,
                                detail: issue.labels.joined(separator: ", "),
                                marked: marks(\.issues))
                        }
                        if shown.isEmpty {
                            Text("No open issues").foregroundStyle(Palette.mute)
                        }
                        if more {
                            Text("and more").foregroundStyle(Palette.mute)
                        }
                    case .off:
                        Text("The repository has issues off").foregroundStyle(Palette.mute)
                    }
                }
                Section("Pull requests") {
                    ForEach(shownPulls, id: \.number) { pull in
                        let author = pull.author.map { " by \($0)" } ?? ""
                        let detail = [
                            pull.mergeability.words,
                            pull.draft ? "draft" : nil,
                            "\(pull.branch)\(author)",
                        ].compactMap { $0 }.joined(separator: " · ")
                        Marking(
                            kind: .pull, number: pull.number, title: pull.title,
                            detail: detail,
                            marked: marks(\.pulls))
                    }
                    if shownPulls.isEmpty {
                        Text("No open pull requests").foregroundStyle(Palette.mute)
                    }
                    if morePulls {
                        Text("and more").foregroundStyle(Palette.mute)
                    }
                }
            case .unhosted?:
                Text("\(project.tag.name) has no repository on GitHub")
                    .foregroundStyle(Palette.mute)
            case nil:
                if failed == nil {
                    ProgressView()
                }
            }
        }
        .navigationTitle("Tackle")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .cancellationAction) {
                Button("Cancel") { dismiss() }
            }
            ToolbarItem(placement: .confirmationAction) {
                Button("Tackle") { tackling = listing?.marked }
                    .disabled(listing?.marks != true)
            }
        }
        .navigationDestination(item: $tackling) { marked in
            AskView(
                place: AskPlace(machine: machine, cwd: project.dir, title: project.tag.name),
                opening: .tackle(marked: marked, asked: marked.asked))
        }
        .refreshable { await load() }
        .task { await load() }
    }

    private func marks(_ kind: WritableKeyPath<Listing, Set<UInt32>>) -> Binding<Set<UInt32>> {
        Binding(
            get: { listing?[keyPath: kind] ?? [] },
            set: { listing?[keyPath: kind] = $0 })
    }

    private func load() async {
        do {
            let listed = try await luned.work(on: machine, project: project.tag.id)
            listing = Listing(listed, keeping: listing)
            failed = nil
        } catch {
            failed = reason(error)
        }
    }
}

private struct Listing {
    let listed: Listed
    var issues: Set<UInt32>
    var pulls: Set<UInt32>

    init(_ listed: Listed, keeping kept: Listing?) {
        self.listed = listed
        issues = (kept?.issues ?? []).intersection(listed.issueNumbers)
        pulls = (kept?.pulls ?? []).intersection(listed.pullNumbers)
    }

    var marks: Bool { !issues.isEmpty || !pulls.isEmpty }

    var marked: Marked { Marked(issues: issues.sorted(), pulls: pulls.sorted()) }
}

private enum WorkKind {
    case issue
    case pull

    func format(_ number: UInt32) -> String {
        precondition(number > 0, "work item number must be non-zero")
        switch self {
        case .issue: return issueNumber(number: number)
        case .pull: return pullNumber(number: number)
        }
    }
}

extension Marked {
    fileprivate var asked: String {
        let named = issues.map(WorkKind.issue.format) + pulls.map(WorkKind.pull.format)
        return "Tackle \(named.joined(separator: ", "))"
    }
}

extension Listed {
    fileprivate var issueNumbers: Set<UInt32> {
        guard case .work(.open(let shown, _), _, _) = self else { return [] }
        return Set(shown.map(\.number))
    }

    fileprivate var pullNumbers: Set<UInt32> {
        guard case .work(_, let shown, _) = self else { return [] }
        return Set(shown.map(\.number))
    }
}

private struct Marking: View {
    let kind: WorkKind
    let number: UInt32
    let title: String
    let detail: String
    @Binding var marked: Set<UInt32>

    var body: some View {
        Button {
            if marked.contains(number) {
                marked.remove(number)
            } else {
                marked.insert(number)
            }
        } label: {
            HStack {
                Image(systemName: marked.contains(number) ? "checkmark.circle.fill" : "circle")
                    .accessibilityLabel(marked.contains(number) ? "Marked" : "Not marked")
                VStack(alignment: .leading) {
                    Text("\(kind.format(number)) \(title)")
                    if !detail.isEmpty {
                        Text(detail).font(.caption).foregroundStyle(Palette.mute)
                    }
                }
            }
        }
        .foregroundStyle(.primary)
    }
}
