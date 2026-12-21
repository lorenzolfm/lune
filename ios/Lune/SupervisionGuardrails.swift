import SwiftUI

struct DestructiveConfirmation {
    let title: String
    let actionTitle: String
    let message: String
    let action: () -> Void

    static func sendEscape(to target: String, action: @escaping () -> Void) -> Self {
        Self(
            title: "Send Escape to \(target)?",
            actionTitle: "Send Escape",
            message: "This interrupts the current prompt or action for \(target).",
            action: action
        )
    }

    static func closeView(_ title: String, action: @escaping () -> Void) -> Self {
        Self(
            title: "Close \(title)?",
            actionTitle: "Close view",
            message: "This closes \(title) and ends its running session.",
            action: action
        )
    }

    static func closeWorktree(_ name: String, action: @escaping () -> Void) -> Self {
        Self(
            title: "Close \(name)?",
            actionTitle: "Close the worktree and its views",
            message: "This closes \(name) and ends every session running in it.",
            action: action
        )
    }

    static func removeMachine(
        _ hosts: [String],
        removesLast: Bool,
        action: @escaping () -> Void
    ) -> Self {
        precondition(!hosts.isEmpty)
        let title: String
        let actionTitle: String
        let stopWatching: String
        if hosts.count == 1, let host = hosts.first {
            title = "Remove \(host)?"
            actionTitle = "Remove machine"
            stopWatching = "Lune will stop watching \(host)."
        } else {
            title = "Remove \(hosts.count) machines?"
            actionTitle = "Remove \(hosts.count) machines"
            stopWatching = "Lune will stop watching \(hosts.joined(separator: ", "))."
        }
        let consequence =
            removesLast
            ? "Removing the last watched machine resets your tabs and clears chat history."
            : "You can add \(hosts.count == 1 ? "it" : "them") again later."
        return Self(
            title: title,
            actionTitle: actionTitle,
            message: "\(stopWatching) \(consequence)",
            action: action
        )
    }
}

struct ActionFailure: Equatable {
    let title: String
    let detail: String

    init(_ title: String, detail: String) {
        self.title = title
        self.detail = detail
    }
}

struct InlineBusyLabel: View {
    let title: String

    init(_ title: String) {
        self.title = title
    }

    var body: some View {
        HStack(spacing: Palette.Spacing.inline) {
            ProgressView()
                .controlSize(.mini)
                .tint(Palette.mute)
            Text(title)
                .font(Palette.Typography.metadata)
                .foregroundStyle(Palette.mute)
        }
        .accessibilityElement(children: .combine)
    }
}

extension View {
    func destructiveConfirmation(_ confirmation: Binding<DestructiveConfirmation?>) -> some View {
        confirmationDialog(
            confirmation.wrappedValue?.title ?? "",
            isPresented: Binding(
                get: { confirmation.wrappedValue != nil },
                set: { if !$0 { confirmation.wrappedValue = nil } }
            ),
            titleVisibility: .visible,
            presenting: confirmation.wrappedValue
        ) { item in
            Button(item.actionTitle, role: .destructive, action: item.action)
        } message: { item in
            Text(item.message)
        }
    }

    func actionFailureAlert(_ failure: Binding<ActionFailure?>) -> some View {
        alert(
            failure.wrappedValue?.title ?? "",
            isPresented: Binding(
                get: { failure.wrappedValue != nil },
                set: { if !$0 { failure.wrappedValue = nil } }
            ),
            presenting: failure.wrappedValue
        ) { _ in
            Button("OK") {}
        } message: { shown in
            Text(shown.detail)
        }
    }
}
