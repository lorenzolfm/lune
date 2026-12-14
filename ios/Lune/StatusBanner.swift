import Accessibility
import Foundation
import SwiftUI

enum AnnouncementPriority: Equatable, Sendable {
    case low
    case `default`
    case high
}

func postAccessibilityAnnouncement(
    _ message: String,
    priority: AnnouncementPriority = .default
) {
    let trimmed = message.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !trimmed.isEmpty else { return }
    var spoken = AttributedString(trimmed)
    switch priority {
    case .low:
        spoken.accessibilitySpeechAnnouncementPriority = .low
    case .default:
        spoken.accessibilitySpeechAnnouncementPriority = .default
    case .high:
        spoken.accessibilitySpeechAnnouncementPriority = .high
    }
    AccessibilityNotification.Announcement(spoken).post()
}

private struct StatusAnnouncement: ViewModifier {
    let message: String?
    let priority: AnnouncementPriority
    let debounce: Duration
    @State private var lastAnnounced: String?

    func body(content: Content) -> some View {
        content
            .task(id: message) {
                guard let trimmed = normalized(message) else {
                    lastAnnounced = nil
                    return
                }
                guard trimmed != lastAnnounced else { return }
                if debounce > .zero {
                    do {
                        try await Task.sleep(for: debounce)
                    } catch {
                        return
                    }
                }
                guard !Task.isCancelled else { return }
                lastAnnounced = trimmed
                postAccessibilityAnnouncement(trimmed, priority: priority)
            }
    }

    private func normalized(_ text: String?) -> String? {
        guard let text else { return nil }
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }
}

private struct ScrollbackAnnouncement<Count: BinaryInteger>: ViewModifier {
    let scrolledBack: Count
    let total: Count
    let debounce: Duration
    @State private var status: String?

    func body(content: Content) -> some View {
        content
            .onChange(of: scrolledBack) { previous, current in
                if current > 0 {
                    status = "\(current) of \(total) lines back"
                } else if previous > 0 {
                    status = "Returned to live view"
                }
            }
            .announceStatus(status, priority: .default, debounce: debounce)
    }
}

extension View {
    func announceStatus(
        _ message: String?,
        priority: AnnouncementPriority = .default,
        debounce: Duration = .zero
    ) -> some View {
        modifier(StatusAnnouncement(message: message, priority: priority, debounce: debounce))
    }

    func announceScrollback<Count: BinaryInteger>(
        _ scrolledBack: Count,
        of total: Count,
        debounce: Duration = .milliseconds(400)
    ) -> some View {
        modifier(
            ScrollbackAnnouncement(
                scrolledBack: scrolledBack, total: total, debounce: debounce
            )
        )
    }
}

struct ErrorRow: View {
    let message: String
    let retry: (() -> Void)?
    let dismiss: (() -> Void)?

    init(
        _ message: String,
        retry: (() -> Void)? = nil,
        dismiss: (() -> Void)? = nil
    ) {
        self.message = message
        self.retry = retry
        self.dismiss = dismiss
    }

    var body: some View {
        ErrorNotice(message, retry: retry, dismiss: dismiss)
            .announceStatus(message, priority: .high)
    }
}

struct StatusBanner<Actions: View>: View {
    enum Tone {
        case status
        case error

        var priority: AnnouncementPriority {
            switch self {
            case .status: .default
            case .error: .high
            }
        }

        var foreground: Color {
            switch self {
            case .status: Palette.mute
            case .error: Palette.red
            }
        }
    }

    let message: String
    let tone: Tone
    let systemImage: String?
    let actions: Actions

    init(
        _ message: String,
        tone: Tone = .status,
        systemImage: String? = nil,
        @ViewBuilder actions: () -> Actions
    ) {
        self.message = message
        self.tone = tone
        self.systemImage = systemImage
        self.actions = actions()
    }

    var body: some View {
        HStack {
            if let systemImage {
                Label(message, systemImage: systemImage)
                    .font(.caption)
                    .foregroundStyle(tone.foreground)
            } else if tone == .error {
                ErrorNotice(message)
                    .font(.caption)
            } else {
                Text(message)
                    .font(.caption)
                    .foregroundStyle(tone.foreground)
            }
            Spacer(minLength: 0)
            actions
        }
        .padding(.horizontal)
        .padding(.vertical, Actions.self == EmptyView.self ? 6 : 0)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Palette.surface)
        .announceStatus(message, priority: tone.priority)
    }
}

extension StatusBanner where Actions == EmptyView {
    init(
        _ message: String,
        tone: Tone = .status,
        systemImage: String? = nil
    ) {
        self.init(message, tone: tone, systemImage: systemImage) {
            EmptyView()
        }
    }
}
