import Foundation
import Testing

struct TouchTargetSourceGuardTests {
    private static let deferredFiles: Set<String> = ["InboxView.swift"]

    @Test func rejectsOuterTouchTargetOnButton() {
        let sample = """
            struct SampleView: View {
                var body: some View {
                    Button("Open Settings") {
                        openURL(settingsURL)
                    }
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(Palette.accent)
                    .touchTarget()
                }
            }
            """
        #expect(OuterTouchTargetScanner.violations(in: sample) == [8])
    }

    @Test func rejectsOuterTouchTargetOnActionInitializerAndProminentButton() {
        let sample = """
            struct SampleView: View {
                var body: some View {
                    VStack {
                        Button("Open Settings") { openURL(settingsURL) }
                            .prominentAction()
                            .touchTarget()
                        Button("Refresh", action: refresh)
                            .touchTarget()
                    }
                }
            }
            """
        #expect(OuterTouchTargetScanner.violations(in: sample) == [6, 8])
    }

    @Test func allowsInnerLabelTouchTargetAndTouchTargetButton() {
        let sample = """
            struct SampleView: View {
                var body: some View {
                    VStack {
                        Button {
                            startingAgent = true
                        } label: {
                            Label("New agent", systemImage: "sparkles")
                                .touchTarget()
                        }
                        .prominentAction()
                        TouchTargetButton("Refresh", action: refresh)
                    }
                }
            }
            """
        #expect(OuterTouchTargetScanner.violations(in: sample).isEmpty)
    }

    @Test func noConflictFreeLuneSourceAppliesTouchTargetOutsideButton() throws {
        let testsFile = URL(fileURLWithPath: #filePath)
        let luneDirectory = testsFile
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .appendingPathComponent("Lune", isDirectory: true)
        let entries = try FileManager.default.contentsOfDirectory(
            at: luneDirectory,
            includingPropertiesForKeys: nil
        )
        let swiftFiles = entries
            .filter { $0.pathExtension == "swift" }
            .sorted { $0.lastPathComponent < $1.lastPathComponent }
        try #require(!swiftFiles.isEmpty)

        var violations: [String] = []
        for fileURL in swiftFiles {
            let fileName = fileURL.lastPathComponent
            if Self.deferredFiles.contains(fileName) {
                continue
            }
            let source = try String(contentsOf: fileURL, encoding: .utf8)
            for line in OuterTouchTargetScanner.violations(in: source) {
                violations.append("\(fileName):\(line)")
            }
        }
        #expect(violations.isEmpty, "Found outer .touchTarget() on Button: \(violations)")
    }
}

private struct OuterTouchTargetScanner {
    private let characters: [Character]

    static func violations(in source: String) -> [Int] {
        OuterTouchTargetScanner(characters: Array(source)).scan()
    }

    private func scan() -> [Int] {
        var index = 0
        var lines: [Int] = []

        while index < characters.count {
            if characters[index] == "\"" {
                index = skipStringLiteral(from: index)
            } else if matchesButtonCallStart(at: index) {
                let afterWord = index + 6
                if let violationLine = outerTouchTargetLine(afterButtonAt: afterWord) {
                    lines.append(violationLine)
                }
                index = afterWord
            } else {
                index += 1
            }
        }
        return lines
    }

    private func matchesButtonCallStart(at start: Int) -> Bool {
        let word: [Character] = ["B", "u", "t", "t", "o", "n"]
        guard start + word.count <= characters.count else { return false }
        if start > 0 {
            let previous = characters[start - 1]
            if isIdentifierBody(previous) || previous == "." {
                return false
            }
        }
        let end = start + word.count
        if end < characters.count, isIdentifierBody(characters[end]) {
            return false
        }
        for offset in 0..<word.count where characters[start + offset] != word[offset] {
            return false
        }
        return true
    }

    private func outerTouchTargetLine(afterButtonAt start: Int) -> Int? {
        guard var cursor = consumeButtonExpression(from: start) else { return nil }

        while cursor < characters.count, characters[cursor] == "." {
            let dotIndex = cursor
            cursor = skipWhitespace(from: cursor + 1)
            let nameStart = cursor
            while cursor < characters.count, isIdentifierBody(characters[cursor]) {
                cursor += 1
            }
            guard cursor > nameStart else { return nil }
            let modifierName = String(characters[nameStart..<cursor])
            cursor = skipWhitespace(from: cursor)
            if modifierName == "touchTarget",
                cursor < characters.count,
                characters[cursor] == "("
            {
                return lineNumber(at: dotIndex)
            }
            cursor = consumeModifierArguments(from: cursor) ?? characters.count
        }
        return nil
    }

    private func consumeButtonExpression(from start: Int) -> Int? {
        var cursor = skipWhitespace(from: start)
        var consumedCall = false

        if cursor < characters.count, characters[cursor] == "(" {
            guard let next = skipBalanced(from: cursor, open: "(", close: ")") else { return nil }
            cursor = skipWhitespace(from: next)
            consumedCall = true
        }

        while cursor < characters.count {
            if characters[cursor] == "{" {
                guard let next = skipBalanced(from: cursor, open: "{", close: "}") else {
                    return nil
                }
                cursor = skipWhitespace(from: next)
                consumedCall = true
            } else if let nextClosure = skipTrailingClosureLabel(from: cursor) {
                cursor = nextClosure
            } else {
                break
            }
        }
        return consumedCall ? cursor : nil
    }

    private func consumeModifierArguments(from start: Int) -> Int? {
        var cursor = start
        if cursor < characters.count, characters[cursor] == "(" {
            guard let next = skipBalanced(from: cursor, open: "(", close: ")") else { return nil }
            cursor = skipWhitespace(from: next)
        }
        while cursor < characters.count {
            if characters[cursor] == "{" {
                guard let next = skipBalanced(from: cursor, open: "{", close: "}") else {
                    return nil
                }
                cursor = skipWhitespace(from: next)
            } else if let nextClosure = skipTrailingClosureLabel(from: cursor) {
                cursor = nextClosure
            } else {
                break
            }
        }
        return cursor
    }

    private func skipTrailingClosureLabel(from start: Int) -> Int? {
        var cursor = start
        while cursor < characters.count, isIdentifierBody(characters[cursor]) {
            cursor += 1
        }
        guard cursor > start else { return nil }
        cursor = skipWhitespace(from: cursor)
        guard cursor < characters.count, characters[cursor] == ":" else { return nil }
        cursor = skipWhitespace(from: cursor + 1)
        guard cursor < characters.count, characters[cursor] == "{" else { return nil }
        return cursor
    }

    private func skipBalanced(from start: Int, open: Character, close: Character) -> Int? {
        var cursor = start + 1
        var depth = 1
        while cursor < characters.count, depth > 0 {
            let current = characters[cursor]
            if current == "\"" {
                cursor = skipStringLiteral(from: cursor)
            } else if current == open {
                depth += 1
                cursor += 1
            } else if current == close {
                depth -= 1
                cursor += 1
            } else {
                cursor += 1
            }
        }
        return depth == 0 ? cursor : nil
    }

    private func skipStringLiteral(from start: Int) -> Int {
        var cursor = start + 1
        while cursor < characters.count {
            let current = characters[cursor]
            if current == "\\" {
                cursor += 2
            } else if current == "\"" {
                return cursor + 1
            } else {
                cursor += 1
            }
        }
        return cursor
    }

    private func skipWhitespace(from start: Int) -> Int {
        var cursor = start
        while cursor < characters.count, characters[cursor].isWhitespace {
            cursor += 1
        }
        return cursor
    }

    private func isIdentifierBody(_ character: Character) -> Bool {
        character.isLetter || character.isNumber || character == "_"
    }

    private func lineNumber(at target: Int) -> Int {
        var line = 1
        for position in 0..<target where characters[position] == "\n" {
            line += 1
        }
        return line
    }
}
