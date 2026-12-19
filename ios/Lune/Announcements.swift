import Accessibility
import Foundation
import LunePhone
import SwiftUI

typealias AnnouncementPriority =
    AttributeScopes.AccessibilityAttributes.AnnouncementPriorityAttribute.AnnouncementPriority

struct Spoken: Equatable {
    let text: String
    let priority: AnnouncementPriority

    init(_ text: String, _ priority: AnnouncementPriority = .default) {
        self.text = text
        self.priority = priority
    }

    static func error(_ why: String) -> Spoken {
        Spoken("Error: \(why)", .high)
    }

    func post() {
        var words = AttributedString(text)
        words.accessibilitySpeechAnnouncementPriority = priority
        AccessibilityNotification.Announcement(words).post()
    }
}

extension Step {
    private static let spokenCharactersMax = 200

    var spoken: Spoken? {
        switch self {
        case .said(let text):
            let words = Step.clipped(Step.withoutMarkdown(text))
            return words.isEmpty ? nil : Spoken(words, .low)
        case .ran(_, let command):
            return Spoken("Ran \(Step.clipped(command))", .low)
        case .denied:
            return .error("A command was denied")
        }
    }

    private static func withoutMarkdown(_ text: String) -> String {
        let options = AttributedString.MarkdownParsingOptions(
            interpretedSyntax: .inlineOnlyPreservingWhitespace)
        guard let parsed = try? AttributedString(markdown: text, options: options) else {
            return text
        }
        return String(parsed.characters)
    }

    private static func clipped(_ text: String) -> String {
        let collapsed = text.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        guard collapsed.count > spokenCharactersMax else { return collapsed }
        return "\(collapsed.prefix(spokenCharactersMax))…"
    }
}

extension TurnStop {
    var spoken: Spoken {
        switch self {
        case .failed(let why): .error(why)
        case .cancelled: Spoken("Cancelled")
        }
    }
}

extension AskTurn {
    func spoken(since before: AskTurn?) -> [Spoken] {
        let heard = before?.id == id ? before : nil
        let steps = steps.dropFirst(heard?.steps.count ?? 0).compactMap(\.spoken)
        guard let stopped, stopped != heard?.stopped else { return steps }
        return steps + [stopped.spoken]
    }
}

struct Scrollback: Equatable {
    let back: UInt32
    let total: UInt32

    func spoken(since before: Scrollback) -> Spoken? {
        guard back > 0 else {
            return before.back > 0 ? Spoken("Returned to live view") : nil
        }
        let stayed = before.back > 0 && before.above == above
        return stayed ? nil : Spoken("\(back) of \(total) lines back")
    }

    private var above: UInt32 {
        precondition(back <= total, "a view is never further back than its scrollback")
        return total - back
    }
}

private struct StatusAnnouncement: ViewModifier {
    let status: Spoken?
    let settles: Duration
    @State private var announced: Spoken?

    func body(content: Content) -> some View {
        content.task(id: status) {
            guard let status else {
                announced = nil
                return
            }
            guard status != announced else { return }
            do {
                try await Task.sleep(for: settles)
            } catch {
                return
            }
            announced = status
            status.post()
        }
    }
}

private struct ScrollbackAnnouncement: ViewModifier {
    private static let settles = Duration.milliseconds(400)

    let scrollback: Scrollback?
    @State private var status: Spoken?

    func body(content: Content) -> some View {
        content
            .onChange(of: scrollback) { before, now in
                guard let before, let now else {
                    status = nil
                    return
                }
                if let spoken = now.spoken(since: before) {
                    status = spoken
                }
            }
            .announce(status, settles: ScrollbackAnnouncement.settles)
    }
}

private struct TurnAnnouncement: ViewModifier {
    let turn: AskTurn?
    @State private var isVisible = false

    func body(content: Content) -> some View {
        content
            .onAppear { isVisible = true }
            .onDisappear { isVisible = false }
            .onChange(of: turn) { before, now in
                guard isVisible, let now else { return }
                for spoken in now.spoken(since: before) {
                    spoken.post()
                }
            }
    }
}

extension View {
    func announce(_ status: Spoken?, settles: Duration = .zero) -> some View {
        modifier(StatusAnnouncement(status: status, settles: settles))
    }

    func announceScrollback(_ scrollback: Scrollback?) -> some View {
        modifier(ScrollbackAnnouncement(scrollback: scrollback))
    }

    func announceNews(of turn: AskTurn?) -> some View {
        modifier(TurnAnnouncement(turn: turn))
    }
}
