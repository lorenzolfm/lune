import Foundation
import Testing

struct TreeViewTests {
    @Test func machineSectionHeaderPreservesHostnameCasing() throws {
        let testsFile = URL(fileURLWithPath: #filePath)
        let treeViewFile =
            testsFile
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .appendingPathComponent("Lune", isDirectory: true)
            .appendingPathComponent("TreeView.swift")
        let source = try String(contentsOf: treeViewFile, encoding: .utf8)
        #expect(
            Self.machineSectionHeaderDisablesTextCase(in: source),
            "MachineSection header must apply .textCase(nil) to preserve machine hostname casing"
        )
    }

    @Test func acceptsMachineSectionHeaderWithTextCaseNil() {
        let sample = """
            private struct MachineSection: View {
                var body: some View {
                    Section {
                        Text(machine.name)
                    } header: {
                        AdaptiveRowHeader(alignment: .center) {
                            Label(machine.name, systemImage: "desktopcomputer")
                        } trailing: {
                            BadgeMark(badge: badge)
                        }
                        .textCase(nil)
                    }
                }
            }
            """
        #expect(Self.machineSectionHeaderDisablesTextCase(in: sample))
    }

    @Test func rejectsMachineSectionHeaderWithoutTextCaseNil() {
        let missing = """
            private struct MachineSection: View {
                var body: some View {
                    Section {
                        Text(machine.name)
                            .textCase(nil)
                    } header: {
                        AdaptiveRowHeader(alignment: .center) {
                            Label(machine.name, systemImage: "desktopcomputer")
                        } trailing: {
                            BadgeMark(badge: badge)
                                .textCase(nil)
                        }
                    }
                }
            }
            """
        #expect(!Self.machineSectionHeaderDisablesTextCase(in: missing))
    }

    private static func machineSectionHeaderDisablesTextCase(in source: String) -> Bool {
        guard
            let sectionRange = source.range(of: "struct MachineSection"),
            let sectionBody = bracedBlock(in: source, startingAfter: sectionRange.upperBound),
            let headerRange = sectionBody.range(of: "header:"),
            let headerBody = bracedBlock(in: sectionBody, startingAfter: headerRange.upperBound)
        else {
            return false
        }
        let topLevel = topLevelSource(in: headerBody)
        return topLevel.contains("AdaptiveRowHeader") && topLevel.contains(".textCase(nil)")
    }

    private static func bracedBlock(in source: String, startingAfter start: String.Index)
        -> String?
    {
        guard let openBrace = source[start...].firstIndex(of: "{") else {
            return nil
        }
        var depth = 0
        var inString = false
        var escaped = false
        var index = openBrace
        while index < source.endIndex {
            let character = source[index]
            if inString {
                if escaped {
                    escaped = false
                } else if character == "\\" {
                    escaped = true
                } else if character == "\"" {
                    inString = false
                }
            } else if character == "\"" {
                inString = true
            } else if character == "{" {
                depth += 1
            } else if character == "}" {
                depth -= 1
                if depth == 0 {
                    let bodyStart = source.index(after: openBrace)
                    return String(source[bodyStart..<index])
                }
            }
            index = source.index(after: index)
        }
        return nil
    }

    private static func topLevelSource(in block: String) -> String {
        var output = ""
        var depth = 0
        var inString = false
        var escaped = false
        for character in block {
            if inString {
                if escaped {
                    escaped = false
                } else if character == "\\" {
                    escaped = true
                } else if character == "\"" {
                    inString = false
                }
                continue
            }
            if character == "\"" {
                inString = true
            } else if character == "{" {
                depth += 1
            } else if character == "}" {
                depth = max(0, depth - 1)
            } else if depth == 0 {
                output.append(character)
            }
        }
        return output
    }
}
