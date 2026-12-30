struct OuterTouchTargetScanner {
    private static let sourceCharactersMax = 1_000_000
    private static let nestingDepthMax = 256
    private static let modifierChainMax = 256
    private static let buttonKeyword: [Character] = Array("Button")
    private static let swiftUIModule: [Character] = Array("SwiftUI")
    private static let initKeyword: [Character] = Array("init")

    private struct StringDelimiter {
        let hashCount: Int
        let isMultiline: Bool
        let bodyStart: Int
    }

    private struct StringFrame {
        let hashCount: Int
        let isMultiline: Bool
        var parenDepth: Int
    }

    private let characters: [Character]

    static func violations(in source: String) -> [Int] {
        let characters = Array(source)
        precondition(
            characters.count <= Self.sourceCharactersMax,
            "source file exceeded scanner character bound"
        )
        return OuterTouchTargetScanner(characters: characters).scan()
    }

    private func scan() -> [Int] {
        var index = 0
        var lines: [Int] = []

        while index < characters.count {
            let before = index
            if isCommentStart(at: index) {
                index = skipComment(from: index)
            } else if stringDelimiter(at: index) != nil {
                index = skipStringLiteral(from: index)
            } else if matchesButtonCallStart(at: index) {
                let afterWord = index + Self.buttonKeyword.count
                if let violationLine = outerTouchTargetLine(afterButtonAt: afterWord) {
                    lines.append(violationLine)
                }
                index = afterWord
            } else {
                index += 1
            }
            assert(index > before)
            assert(index <= characters.count)
        }
        return lines
    }

    private func matchesButtonCallStart(at start: Int) -> Bool {
        assert(start >= 0)
        assert(start < characters.count)
        guard matchesWord(Self.buttonKeyword, at: start) else { return false }
        let end = start + Self.buttonKeyword.count
        if end < characters.count, isIdentifierBody(characters[end]) {
            return false
        }
        guard start > 0 else { return true }
        let previous = characters[start - 1]
        if isIdentifierBody(previous) { return false }
        if previous == "." { return isPrecededBySwiftUIModule(beforeDotAt: start - 1) }
        return true
    }

    private func isPrecededBySwiftUIModule(beforeDotAt dotIndex: Int) -> Bool {
        assert(dotIndex >= 0)
        assert(dotIndex < characters.count)
        assert(characters[dotIndex] == ".")
        var end = dotIndex
        while end > 0, characters[end - 1].isWhitespace {
            end -= 1
        }
        let moduleStart = end - Self.swiftUIModule.count
        guard moduleStart >= 0 else { return false }
        if moduleStart > 0 {
            let before = characters[moduleStart - 1]
            if isIdentifierBody(before) || before == "." { return false }
        }
        return matchesWord(Self.swiftUIModule, at: moduleStart)
    }

    private func outerTouchTargetLine(afterButtonAt start: Int) -> Int? {
        assert(start >= 0)
        assert(start <= characters.count)
        guard var cursor = consumeButtonExpression(from: start) else { return nil }
        var modifierCount = 0

        while cursor < characters.count, characters[cursor] == "." {
            precondition(
                modifierCount < Self.modifierChainMax,
                "modifier chain exceeded scanner bound"
            )
            modifierCount += 1
            let dotIndex = cursor
            cursor = skipTrivia(from: cursor + 1)
            let nameStart = cursor
            while cursor < characters.count, isIdentifierBody(characters[cursor]) {
                cursor += 1
            }
            guard cursor > nameStart else { return nil }
            let modifierName = String(characters[nameStart..<cursor])
            cursor = skipTrivia(from: cursor)
            if modifierName == "touchTarget",
                cursor < characters.count,
                characters[cursor] == "("
            {
                return lineNumber(at: dotIndex)
            }
            guard let next = consumeModifierArguments(from: cursor) else { return nil }
            assert(next >= cursor)
            cursor = next
        }
        return nil
    }

    private func consumeButtonExpression(from start: Int) -> Int? {
        var cursor = skipTrivia(from: start)
        if cursor < characters.count, characters[cursor] == "<" {
            guard let next = skipBalanced(from: cursor, open: "<", close: ">") else { return nil }
            cursor = skipTrivia(from: next)
        }
        if cursor < characters.count, characters[cursor] == "." {
            let initStart = skipTrivia(from: cursor + 1)
            let initEnd = initStart + Self.initKeyword.count
            if matchesWord(Self.initKeyword, at: initStart),
                initEnd >= characters.count || !isIdentifierBody(characters[initEnd])
            {
                cursor = skipTrivia(from: initEnd)
            }
        }

        var consumedCall = false
        if cursor < characters.count, characters[cursor] == "(" {
            guard let next = skipBalanced(from: cursor, open: "(", close: ")") else { return nil }
            cursor = skipTrivia(from: next)
            consumedCall = true
        }
        guard let afterClosures = consumeTrailingClosures(from: cursor) else { return nil }
        if afterClosures > cursor { consumedCall = true }
        return consumedCall ? afterClosures : nil
    }

    private func consumeModifierArguments(from start: Int) -> Int? {
        var cursor = start
        if cursor < characters.count, characters[cursor] == "(" {
            guard let next = skipBalanced(from: cursor, open: "(", close: ")") else { return nil }
            cursor = skipTrivia(from: next)
        }
        return consumeTrailingClosures(from: cursor)
    }

    private func consumeTrailingClosures(from start: Int) -> Int? {
        var cursor = start
        while cursor < characters.count {
            let before = cursor
            if characters[cursor] == "{" {
                guard let next = skipBalanced(from: cursor, open: "{", close: "}") else {
                    return nil
                }
                cursor = skipTrivia(from: next)
            } else if let nextClosure = skipTrailingClosureLabel(from: cursor) {
                cursor = nextClosure
            } else {
                break
            }
            assert(cursor > before)
        }
        return cursor
    }

    private func skipTrailingClosureLabel(from start: Int) -> Int? {
        var cursor = start
        while cursor < characters.count, isIdentifierBody(characters[cursor]) {
            cursor += 1
        }
        guard cursor > start else { return nil }
        cursor = skipTrivia(from: cursor)
        guard cursor < characters.count, characters[cursor] == ":" else { return nil }
        cursor = skipTrivia(from: cursor + 1)
        guard cursor < characters.count, characters[cursor] == "{" else { return nil }
        return cursor
    }

    private func skipBalanced(from start: Int, open: Character, close: Character) -> Int? {
        assert(start >= 0)
        assert(start < characters.count)
        assert(characters[start] == open)
        var cursor = start + 1
        var depth = 1
        while cursor < characters.count, depth > 0 {
            let before = cursor
            if isCommentStart(at: cursor) {
                cursor = skipComment(from: cursor)
            } else if stringDelimiter(at: cursor) != nil {
                cursor = skipStringLiteral(from: cursor)
            } else if characters[cursor] == open {
                precondition(depth < Self.nestingDepthMax, "nesting depth exceeded scanner bound")
                depth += 1
                cursor += 1
            } else if characters[cursor] == close {
                depth -= 1
                cursor += 1
            } else {
                cursor += 1
            }
            assert(cursor > before)
        }
        return depth == 0 ? cursor : nil
    }
}

extension OuterTouchTargetScanner {
    private func stringDelimiter(at start: Int) -> StringDelimiter? {
        var cursor = start
        while cursor < characters.count, characters[cursor] == "#" {
            cursor += 1
        }
        let hashCount = cursor - start
        guard cursor < characters.count, characters[cursor] == "\"" else { return nil }
        let isMultiline =
            cursor + 2 < characters.count
            && characters[cursor + 1] == "\""
            && characters[cursor + 2] == "\""
        return StringDelimiter(
            hashCount: hashCount,
            isMultiline: isMultiline,
            bodyStart: cursor + (isMultiline ? 3 : 1)
        )
    }

    private func skipStringLiteral(from start: Int) -> Int {
        guard let initial = stringDelimiter(at: start) else {
            preconditionFailure("skipStringLiteral requires a string delimiter")
        }
        var stack: [StringFrame] = [
            StringFrame(
                hashCount: initial.hashCount, isMultiline: initial.isMultiline, parenDepth: 0
            )
        ]
        var cursor = initial.bodyStart
        while cursor < characters.count, !stack.isEmpty {
            let before = cursor
            if stack[stack.count - 1].parenDepth == 0 {
                cursor = advanceStringText(from: cursor, stack: &stack)
            } else {
                cursor = advanceStringInterpolation(from: cursor, stack: &stack)
            }
            assert(cursor > before)
        }
        assert(cursor > start)
        assert(cursor <= characters.count)
        return cursor
    }

    private func advanceStringText(from cursor: Int, stack: inout [StringFrame]) -> Int {
        let topIndex = stack.count - 1
        let top = stack[topIndex]
        if let afterClose = matchClosingQuote(
            at: cursor, hashCount: top.hashCount, isMultiline: top.isMultiline
        ) {
            stack.removeLast()
            return afterClose
        }
        if characters[cursor] == "\\", hasHashes(top.hashCount, at: cursor + 1) {
            let afterHashes = cursor + 1 + top.hashCount
            if afterHashes < characters.count, characters[afterHashes] == "(" {
                stack[topIndex].parenDepth = 1
                return afterHashes + 1
            }
            return min(afterHashes + 1, characters.count)
        }
        return cursor + 1
    }

    private func advanceStringInterpolation(from cursor: Int, stack: inout [StringFrame]) -> Int {
        let topIndex = stack.count - 1
        if isCommentStart(at: cursor) { return skipComment(from: cursor) }
        if let nested = stringDelimiter(at: cursor) {
            precondition(
                stack.count < Self.nestingDepthMax,
                "string interpolation nesting exceeded scanner bound"
            )
            stack.append(
                StringFrame(
                    hashCount: nested.hashCount, isMultiline: nested.isMultiline, parenDepth: 0
                )
            )
            return nested.bodyStart
        }
        if characters[cursor] == "(" {
            precondition(
                stack[topIndex].parenDepth < Self.nestingDepthMax,
                "interpolation parenthesis nesting exceeded scanner bound"
            )
            stack[topIndex].parenDepth += 1
        } else if characters[cursor] == ")" {
            stack[topIndex].parenDepth -= 1
        }
        return cursor + 1
    }

    private func matchClosingQuote(at start: Int, hashCount: Int, isMultiline: Bool) -> Int? {
        let quoteCount = isMultiline ? 3 : 1
        guard start + quoteCount + hashCount <= characters.count else { return nil }
        for offset in 0..<quoteCount where characters[start + offset] != "\"" { return nil }
        guard hasHashes(hashCount, at: start + quoteCount) else { return nil }
        return start + quoteCount + hashCount
    }

    private func hasHashes(_ count: Int, at start: Int) -> Bool {
        guard start + count <= characters.count else { return false }
        for offset in 0..<count where characters[start + offset] != "#" { return false }
        return true
    }

    private func isCommentStart(at start: Int) -> Bool {
        guard start + 1 < characters.count, characters[start] == "/" else { return false }
        return characters[start + 1] == "/" || characters[start + 1] == "*"
    }

    private func skipComment(from start: Int) -> Int {
        assert(isCommentStart(at: start))
        var cursor = start + 2
        if characters[start + 1] == "/" {
            while cursor < characters.count, characters[cursor] != "\n" { cursor += 1 }
            return cursor
        }
        var depth = 1
        while cursor < characters.count, depth > 0 {
            if cursor + 1 < characters.count,
                characters[cursor] == "/", characters[cursor + 1] == "*"
            {
                precondition(depth < Self.nestingDepthMax, "comment nesting exceeded scanner bound")
                depth += 1
                cursor += 2
            } else if cursor + 1 < characters.count,
                characters[cursor] == "*", characters[cursor + 1] == "/"
            {
                depth -= 1
                cursor += 2
            } else {
                cursor += 1
            }
        }
        assert(cursor > start)
        assert(cursor <= characters.count)
        return cursor
    }

    private func skipTrivia(from start: Int) -> Int {
        var cursor = start
        while cursor < characters.count {
            if characters[cursor].isWhitespace {
                cursor += 1
            } else if isCommentStart(at: cursor) {
                cursor = skipComment(from: cursor)
            } else {
                break
            }
        }
        return cursor
    }

    private func matchesWord(_ word: [Character], at start: Int) -> Bool {
        guard start >= 0, start + word.count <= characters.count else { return false }
        for offset in 0..<word.count where characters[start + offset] != word[offset] {
            return false
        }
        return true
    }

    private func isIdentifierBody(_ character: Character) -> Bool {
        character.isLetter || character.isNumber || character == "_"
    }

    private func lineNumber(at target: Int) -> Int {
        assert(target >= 0)
        assert(target <= characters.count)
        var line = 1
        for position in 0..<target where characters[position] == "\n" { line += 1 }
        assert(line >= 1)
        return line
    }
}
