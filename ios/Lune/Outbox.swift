import LunePhone
import SwiftUI

enum OutboxSendOutcome: Equatable {
    case skipped
    case sent
    case failed
    case cancelled
}

@Observable
final class Outbox {
    var typed = ""
    private(set) var outgoing: Outgoing = .typing

    var locked: Bool { outgoing.locked() }

    var ready: Bool {
        !locked && !typed.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    @discardableResult
    func send(_ going: (String) async throws -> Void) async -> OutboxSendOutcome {
        guard let sending = outgoing.send(typed: typed), case .sending(let words) = sending
        else { return .skipped }
        outgoing = sending
        let outcome: OutboxSendOutcome
        do {
            try await going(words)
            outgoing = outgoing.arrived()
            outcome = .sent
        } catch {
            if Task.isCancelled || error is CancellationError {
                outgoing = .typing
                outcome = .cancelled
            } else {
                outgoing = outgoing.unsent(why: reason(error))
                outcome = .failed
            }
        }
        if outgoing.clears() {
            typed = ""
        }
        return outcome
    }

    func movedOn() {
        outgoing = outgoing.movedOn()
    }

    func takeDraft() -> String? {
        guard !locked, !typed.isEmpty else { return nil }
        let draft = typed
        typed = ""
        outgoing = .typing
        return draft
    }

    func loadDraft(_ words: String) -> Bool {
        let existing = typed.trimmingCharacters(in: .whitespacesAndNewlines)
        if existing.isEmpty || typed == words {
            typed = words
            return true
        }
        return false
    }
}

struct SendButton: View {
    let title: String
    let systemImage: String
    let outbox: Outbox
    var enabled = true
    var touchTarget = false
    let action: () -> Void

    var body: some View {
        if outbox.locked {
            if touchTarget {
                ProgressView().accessibilityLabel("Sending").touchTarget()
            } else {
                ProgressView().accessibilityLabel("Sending")
            }
        } else if touchTarget {
            Button(action: action) {
                Label(title, systemImage: systemImage).touchTarget()
            }
            .disabled(!enabled || !outbox.ready)
        } else {
            Button(title, systemImage: systemImage, action: action)
                .disabled(!enabled || !outbox.ready)
        }
    }
}

struct OutboxNote: View {
    let outbox: Outbox
    var enabled = true
    let retry: () -> Void

    var body: some View {
        switch outbox.outgoing {
        case .sent(let words):
            Label {
                VStack(alignment: .leading) {
                    Text("Sent").font(.caption).foregroundStyle(Palette.mute)
                    Text(words).textSelection(.enabled)
                }
            } icon: {
                Image(systemName: "checkmark.circle.fill").foregroundStyle(Palette.green)
            }
            .accessibilityElement(children: .combine)
        case .failed(_, let why):
            ErrorNotice(why, retry: retry, retryStatus: enabled && outbox.ready ? .ready : .blocked)
        case .typing, .sending:
            EmptyView()
        }
    }
}

private struct OutboxTypingModifier: ViewModifier {
    let outbox: Outbox

    func body(content: Content) -> some View {
        content
            .disabled(outbox.locked)
            .opacity(outbox.locked ? 0.5 : 1)
    }
}

extension Outgoing {
    func outboxSensoryFeedback(isActive: Bool = true) -> SensoryFeedback? {
        guard isActive else { return nil }
        switch self {
        case .sent: return .impact(weight: .light)
        case .failed: return .error
        case .typing, .sending: return nil
        }
    }
}

private struct OutboxFeedbackModifier: ViewModifier {
    let outbox: Outbox
    let isActive: Bool
    @Environment(AnnouncementBus.self) private var announcements

    func body(content: Content) -> some View {
        content
            .onChange(of: outbox.outgoing) { _, now in
                guard isActive, let spoken = now.spoken else { return }
                announcements.post(spoken)
            }
            .sensoryFeedback(trigger: outbox.outgoing) { _, now in
                now.outboxSensoryFeedback(isActive: isActive)
            }
    }
}

extension View {
    func typed(into outbox: Outbox) -> some View {
        modifier(OutboxTypingModifier(outbox: outbox))
    }

    func outboxFeedback(_ outbox: Outbox, isActive: Bool = true) -> some View {
        modifier(OutboxFeedbackModifier(outbox: outbox, isActive: isActive))
    }

    func draftReplaceAlert(
        pending: Binding<String?>,
        outbox: Outbox,
        typing: FocusState<Bool>.Binding
    ) -> some View {
        alert(
            "Replace current draft?",
            isPresented: Binding(
                get: { pending.wrappedValue != nil },
                set: { if !$0 { pending.wrappedValue = nil } }
            ),
            presenting: pending.wrappedValue
        ) { words in
            Button("Replace", role: .destructive) {
                outbox.typed = words
                typing.wrappedValue = true
            }
            Button("Cancel", role: .cancel) {}
        } message: { _ in
            Text("Replacing your draft will discard the unsent text in the composer.")
        }
        .dismissOnPushRoute(pending)
    }
}
