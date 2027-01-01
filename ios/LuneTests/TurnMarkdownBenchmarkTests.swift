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

    private static func reparseTranscript(_ messages: [String]) -> (
        parses: Int, rendered: [AttributedString]
    ) {
        var parses = 0
        var rendered: [AttributedString] = []
        for index in messages.indices {
            rendered = messages[...index].map { message in
                parses += 1
                return StepMarkdown.parse(message)
            }
        }
        return (parses, rendered)
    }

    @Test func fiftyStreamedStepsParseOnceEachAndPreserveEarlierTurns() {
        let payloads = Self.samplePayloads()
        let totalSteps = Self.turnCount * Self.stepsPerTurn
        let clock = ContinuousClock()

        let messages = payloads.flatMap { $0 }
        let start = clock.now
        let baseline = Self.reparseTranscript(messages)
        let baselineElapsed = start.duration(to: clock.now)

        var optimizedParses = 0
        var turns: [AskTurn] = []
        var previousExchanges: [ChatExchange] = []
        var previousSections: [TurnSection] = []
        var equalPriorTurns = 0
        let optimizedElapsed = clock.measure {
            for (turnIndex, turnPayloads) in payloads.enumerated() {
                turns.append(AskTurn(words: "Turn \(turnIndex)"))
                for text in turnPayloads {
                    turns[turnIndex].append(.said(text: text)) { raw in
                        optimizedParses += 1
                        return StepMarkdown.parse(raw)
                    }
                    let currentExchanges = turns.map {
                        ChatExchange(turn: $0, harness: .claudeCode)
                    }
                    let currentSections = turns.map { TurnSection(turn: $0) }
                    for prior in 0..<turnIndex {
                        if currentExchanges[prior] == previousExchanges[prior],
                            currentSections[prior] == previousSections[prior]
                        {
                            equalPriorTurns += 1
                        }
                    }
                    previousExchanges = currentExchanges
                    previousSections = currentSections
                }
            }
        }

        let optimizedRendered = turns.flatMap { turn in
            turn.steps.compactMap { step -> AttributedString? in
                if case .said(_, let rendered) = step.content {
                    return rendered
                }
                return nil
            }
        }

        #expect(optimizedParses == totalSteps)
        #expect(baseline.parses == totalSteps * (totalSteps + 1) / 2)
        #expect(equalPriorTurns == Self.stepsPerTurn * Self.turnCount * (Self.turnCount - 1) / 2)
        #expect(optimizedRendered == baseline.rendered)
        print("Reparsing took \(baselineElapsed), cached rendering took \(optimizedElapsed)")
    }
}
