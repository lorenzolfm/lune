import Foundation
import LunePhone
import Testing

@testable import Lune

@MainActor
struct TurnMarkdownBenchmarkTests {
    private static let turnCount = 5
    private static let stepsPerTurn = 10

    private static func samplePayloads() -> [[String]] {
        (0..<turnCount).map { turn in
            (0..<stepsPerTurn).map { step in
                "Turn **\(turn)** step `\(step)`: see [docs](https://example.com/\(turn)/\(step))\n"
                    + "Checked *\(step + 1)* items and preserved whitespace."
            }
        }
    }

    @Test func preParsedTurnsScaleLinearlyAcrossFiftyStepMultiTurnTranscript() {
        let payloads = Self.samplePayloads()
        let totalSteps = Self.turnCount * Self.stepsPerTurn
        let clock = ContinuousClock()

        var baselineParses = 0
        var baselineTurns: [[String]] = []
        var baselineRendered: [AttributedString] = []
        let baselineElapsed = clock.measure {
            for turnPayloads in payloads {
                baselineTurns.append([])
                let turnIndex = baselineTurns.count - 1
                for text in turnPayloads {
                    baselineTurns[turnIndex].append(text)
                    baselineRendered.removeAll(keepingCapacity: true)
                    for existingTurn in baselineTurns {
                        for existingText in existingTurn {
                            baselineParses += 1
                            baselineRendered.append(StepMarkdown.parse(existingText))
                        }
                    }
                }
            }
        }

        var optimizedParses = 0
        var turns: [AskTurn] = []
        var previousExchanges: [ChatExchange] = []
        var previousSections: [TurnSection] = []
        var unchangedTurnsSkipped = 0
        let optimizedElapsed = clock.measure {
            for (turnIndex, turnPayloads) in payloads.enumerated() {
                turns.append(AskTurn(words: "Turn \(turnIndex)"))
                for text in turnPayloads {
                    turns[turnIndex].append(.said(text: text)) { raw in
                        optimizedParses += 1
                        return StepMarkdown.parse(raw)
                    }
                    let currentExchanges = turns.map {
                        ChatExchange(
                            turn: $0, harness: .claudeCode, canRetry: false, canEdit: false)
                    }
                    let currentSections = turns.map {
                        TurnSection(turn: $0, canRetry: false, canEdit: false)
                    }
                    for prior in 0..<turnIndex {
                        if prior < previousExchanges.count,
                            currentExchanges[prior] == previousExchanges[prior],
                            currentSections[prior] == previousSections[prior]
                        {
                            unchangedTurnsSkipped += 1
                        }
                    }
                    previousExchanges = currentExchanges
                    previousSections = currentSections
                }
            }
        }

        let optimizedRendered = turns.flatMap { turn in
            turn.renderedSteps.compactMap { step -> AttributedString? in
                if case .said(_, let rendered) = step.content {
                    return rendered
                }
                return nil
            }
        }

        #expect(optimizedParses == totalSteps)
        #expect(baselineParses == totalSteps * (totalSteps + 1) / 2)
        #expect(unchangedTurnsSkipped > 0)
        #expect(optimizedRendered == baselineRendered)
        #expect(optimizedElapsed < baselineElapsed)
    }
}
