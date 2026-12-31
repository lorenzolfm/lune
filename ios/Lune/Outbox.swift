import Foundation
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
    var typed = "" {
        didSet {
            if !hasDraft {
                dismissFailure()
                assert(outgoing.dismissFailure() == outgoing)
            }
        }
    }
    private(set) var outgoing: Outgoing = .typing

    var locked: Bool { outgoing.locked() }

    private var hasDraft: Bool {
        !typed.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    var ready: Bool {
        !locked && hasDraft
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

    func dismissFailure() {
        let wasLocked = locked
        let next = outgoing.dismissFailure()
        if next != outgoing {
            outgoing = next
        }
        assert(outgoing.dismissFailure() == outgoing)
        assert(locked == wasLocked)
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

    @discardableResult
    func replaceDraft(_ words: String) -> Bool {
        guard !locked else { return false }
        typed = words
        dismissFailure()
        assert(typed == words)
        assert(outgoing.dismissFailure() == outgoing)
        return true
    }

    func loadDraft(_ words: String) -> Bool {
        guard !locked else { return false }
        if !hasDraft || typed == words {
            let replaced = replaceDraft(words)
            assert(replaced)
            assert(outgoing.dismissFailure() == outgoing)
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
    private enum Retry {
        case unavailable
        case available(enabled: Bool, action: () -> Void)
    }

    let outbox: Outbox
    private let retry: Retry

    init(outbox: Outbox) {
        self.outbox = outbox
        self.retry = .unavailable
    }

    init(outbox: Outbox, enabled: Bool = true, retry: @escaping () -> Void) {
        self.outbox = outbox
        self.retry = .available(enabled: enabled, action: retry)
    }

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
            switch retry {
            case .unavailable:
                ErrorNotice(why, dismiss: outbox.dismissFailure)
            case .available(let enabled, let action):
                ErrorNotice(
                    why,
                    retry: action,
                    retryStatus: enabled && outbox.ready ? .ready : .blocked,
                    dismiss: outbox.dismissFailure
                )
            }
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
    var sensoryFeedback: SensoryFeedback? {
        switch self {
        case .sent: .impact(weight: .light)
        case .failed: .error
        case .typing, .sending: nil
        }
    }
}

struct OutboxFeedback: Equatable {
    let spoken: Spoken?
    let sensory: SensoryFeedback?

    static let none = OutboxFeedback(outgoing: .typing, isActive: false)

    init(outgoing: Outgoing, isActive: Bool) {
        if isActive {
            spoken = outgoing.spoken
            sensory = outgoing.sensoryFeedback
        } else {
            spoken = nil
            sensory = nil
        }
    }
}

private struct OutboxFeedbackModifier: ViewModifier {
    let outbox: Outbox
    let isActive: Bool
    let surface: UUID
    @Environment(AnnouncementBus.self) private var announcements
    @State private var isVisible = false

    private var canEmit: Bool {
        isVisible && isActive && announcements.isFrontmost(surface)
    }

    private func feedback(for outgoing: Outgoing) -> OutboxFeedback {
        OutboxFeedback(outgoing: outgoing, isActive: canEmit)
    }

    func body(content: Content) -> some View {
        content
            .onAppear {
                isVisible = true
                if isActive {
                    announcements.uncover(surface)
                }
            }
            .onDisappear {
                isVisible = false
                announcements.close(surface)
            }
            .onChange(of: isActive) { _, active in
                announcements.setActive(isVisible && active, surface: surface)
            }
            .onChange(of: outbox.outgoing) { _, now in
                guard let spoken = feedback(for: now).spoken else { return }
                announcements.post(spoken, on: surface)
            }
            .sensoryFeedback(trigger: outbox.outgoing) { _, now in
                feedback(for: now).sensory
            }
    }
}

extension View {
    func typed(into outbox: Outbox) -> some View {
        modifier(OutboxTypingModifier(outbox: outbox))
    }

    func outboxFeedback(_ outbox: Outbox, isActive: Bool = true, surface: UUID) -> some View {
        modifier(OutboxFeedbackModifier(outbox: outbox, isActive: isActive, surface: surface))
    }

    func draftReplaceAlert(
        pending: Binding<String?>,
        outbox: Outbox,
        typing: FocusState<Bool>.Binding
    ) -> some View {
        draftReplaceAlert(pending: pending, typing: typing) { outbox.replaceDraft($0) }
    }

    func draftReplaceAlert<Pending>(
        pending: Binding<Pending?>,
        typing: FocusState<Bool>.Binding,
        replace: @escaping (Pending) -> Bool
    ) -> some View {
        alert(
            "Replace current draft?",
            isPresented: Binding(
                get: { pending.wrappedValue != nil },
                set: { if !$0 { pending.wrappedValue = nil } }
            ),
            presenting: pending.wrappedValue
        ) { draft in
            Button("Replace", role: .destructive) {
                if replace(draft) {
                    typing.wrappedValue = true
                }
            }
            Button("Cancel", role: .cancel) {}
        } message: { _ in
            Text("Replacing your draft will discard the unsent text in the composer.")
        }
        .dismissOnPushRoute(pending)
    }
}
