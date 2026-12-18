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

    static func abortFlow(on worktree: String, action: @escaping () -> Void) -> Self {
        Self(
            title: "Abort flow on \(worktree)?",
            actionTitle: "Abort flow",
            message: "This stops the active flow on \(worktree).",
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
            message: "This closes \(name) and any open views inside it.",
            action: action
        )
    }
}

struct ActionFailure: Equatable {
    let title: String
    let detail: String

    init(_ title: String = "Action failed", detail: String) {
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
        HStack(spacing: 6) {
            ProgressView()
                .controlSize(.mini)
                .tint(Palette.mute)
            Text(title)
                .font(.caption)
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
