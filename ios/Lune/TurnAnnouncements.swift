import Accessibility
import Foundation
import LunePhone

extension Step {
    private static let spokenCharactersMax = 200
    private static let markdownCharactersMax = 4096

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
        let trimmed = text.drop(while: \.isWhitespace)
        let sample = trimmed.prefix(markdownCharactersMax)
        let plain = parsedMarkdown(String(sample))
        let saysAll = trimmed[sample.endIndex...].allSatisfy(\.isWhitespace)
        return saysAll ? plain : plain + "…"
    }

    private static func parsedMarkdown(_ sample: String) -> String {
        let options = AttributedString.MarkdownParsingOptions(
            interpretedSyntax: .inlineOnlyPreservingWhitespace)
        guard let parsed = try? AttributedString(markdown: sample, options: options) else {
            return sample
        }
        return String(parsed.characters)
    }

    private static func clipped(_ text: String) -> String {
        var result = ""
        result.reserveCapacity(spokenCharactersMax + 1)
        var pendingSpace = false
        var collected = 0
        for character in text {
            if character.isWhitespace {
                if !result.isEmpty {
                    pendingSpace = true
                }
                continue
            }
            if pendingSpace {
                if collected == spokenCharactersMax {
                    result.append("…")
                    return result
                }
                result.append(" ")
                collected += 1
                pendingSpace = false
            }
            if collected == spokenCharactersMax {
                result.append("…")
                return result
            }
            result.append(character)
            collected += 1
        }
        return result
    }
}

extension TurnStop {
    var spoken: Spoken {
        switch self {
        case .failed(let why): .error(why)
        case .cancelled: .cancelled
        }
    }
}

struct TurnAnnouncementKey: Equatable {
    let turnID: AskTurn.ID?
    let stepCount: Int
    let stopped: TurnStop?

    init(_ turn: AskTurn?) {
        turnID = turn?.id
        stepCount = turn?.renderedSteps.count ?? 0
        stopped = turn?.stopped
    }

    func news(
        for turn: AskTurn?,
        isVisible: Bool,
        voiceOverEnabled: Bool,
        switchControlEnabled: Bool
    ) -> [Spoken] {
        guard isVisible, voiceOverEnabled || switchControlEnabled, let turn else { return [] }
        return turn.spoken(since: self)
    }
}

extension SettledSpoken {
    static func waiting(for target: String) -> SettledSpoken {
        precondition(!target.isEmpty, "waiting announcement target must not be empty")
        return SettledSpoken(
            Spoken("Waiting for \(target)", .low), settles: AnnouncementBus.busySettle)
    }
}

extension AskView {
    static func waitingAnnouncement(isWaiting: Bool) -> SettledSpoken? {
        isWaiting ? .waiting(for: "Claude") : nil
    }
}

extension AskTurn {
    func spoken(since before: TurnAnnouncementKey) -> [Spoken] {
        let sameTurn = before.turnID == id
        let heardSteps = sameTurn ? before.stepCount : 0
        let heardStopped = sameTurn ? before.stopped : nil
        let news = renderedSteps.dropFirst(heardSteps).compactMap { $0.rawStep.spoken }
        guard let stopped, stopped != heardStopped else { return news }
        return news + [stopped.spoken]
    }
}
