import LunePhone
import SwiftUI

struct ProjectDot: View {
    let colour: Rgb

    var body: some View {
        Image(systemName: "circle.fill")
            .imageScale(.small)
            .foregroundStyle(Color(colour))
            .accessibilityHidden(true)
    }
}

struct ProjectLabel: View {
    let project: ProjectTag
    var worktree: String?

    var body: some View {
        Label {
            Text(words)
        } icon: {
            ProjectDot(colour: project.colour)
        }
    }

    private var words: String {
        guard let worktree else { return project.name }
        return "\(project.name) › \(worktree)"
    }
}
