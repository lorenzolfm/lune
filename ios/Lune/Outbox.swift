import LunePhone
import SwiftUI

@Observable
final class Outbox {
    var typed = ""
    private(set) var outgoing: Outgoing = .typing

    var locked: Bool { outgoing.locked() }

    var ready: Bool {
        !locked && !typed.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    func send(_ going: (String) async throws -> Void) async {
        guard let sending = outgoing.send(typed: typed), case .sending(let words) = sending
        else { return }
        outgoing = sending
        do {
            try await going(words)
            outgoing = outgoing.arrived()
        } catch is CancellationError {
            outgoing = .typing
        } catch {
            if Task.isCancelled {
                outgoing = .typing
            } else {
                outgoing = outgoing.unsent(why: reason(error))
            }
        }
        if outgoing.clears() {
            typed = ""
        }
    }

    func movedOn() {
        outgoing = outgoing.movedOn()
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
            VStack(alignment: .leading, spacing: 8) {
                ErrorNotice(why)
                Button("Retry", systemImage: "arrow.clockwise", action: retry)
                    .disabled(!enabled || !outbox.ready)
            }
        case .typing, .sending:
            EmptyView()
        }
    }
}

extension View {
    func typed(into outbox: Outbox) -> some View {
        disabled(outbox.locked)
            .opacity(outbox.locked ? 0.5 : 1)
            .onChange(of: outbox.outgoing) { _, now in
                if let told = now.told() {
                    AccessibilityNotification.Announcement(told).post()
                }
            }
            .sensoryFeedback(trigger: outbox.outgoing) { _, now in
                switch now {
                case .sent: .impact(weight: .light)
                case .failed: .error
                case .typing, .sending: nil
                }
            }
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
            )
        ) {
            Button("Replace", role: .destructive) {
                if let words = pending.wrappedValue {
                    outbox.typed = words
                    typing.wrappedValue = true
                }
                pending.wrappedValue = nil
            }
            Button("Cancel", role: .cancel) {
                pending.wrappedValue = nil
            }
        } message: {
            Text(
                "Replacing your draft will discard the unsent text in the composer."
            )
        }
    }
}
