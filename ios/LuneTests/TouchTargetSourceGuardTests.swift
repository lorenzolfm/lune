import Foundation
import Testing

struct TouchTargetSourceGuardTests {
    private static let filesMax = 1_024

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

    @Test func rejectsQualifiedGenericInitAndNestedOuterTouchTarget() {
        let sample = """
            struct SampleView: View {
                var body: some View {
                    VStack {
                        SwiftUI.Button("Open") { open() }
                            .touchTarget()
                        Button<Text>("Generic", action: run)
                            .touchTarget()
                        Button.init("Init", action: run)
                            .touchTarget()
                        Button("Outer") { outer() }
                            .confirmationDialog("Sure?", isPresented: $show) {
                                Button("Inner") { inner() }
                                    .touchTarget()
                            }
                    }
                }
            }
            """
        #expect(OuterTouchTargetScanner.violations(in: sample) == [5, 7, 9, 13])
    }

    @Test func handlesInterpolationsMultilineAndRawStringsWithoutDesync() {
        let sample =
            "struct SampleView: View {\n"
            + "    let ignored = \"Button(\\\"fake\\\") {}.touchTarget()\"\n"
            + "    let multiline = \"\"\"\n"
            + "    single quote \" inside multiline\n"
            + "    Button(\"also fake\") {}.touchTarget()\n"
            + "    \"\"\"\n"
            + "    let raw = #\"quote \" inside raw\"#\n"
            + "    var body: some View {\n"
            + "        Button(\"Retry \\(label ?? \")\")\") { retry() }\n"
            + "            .touchTarget()\n"
            + "    }\n"
            + "}\n"
        #expect(OuterTouchTargetScanner.violations(in: sample) == [10])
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

    @Test func noLuneSourceAppliesTouchTargetOutsideButton() throws {
        let testsFile = URL(fileURLWithPath: #filePath)
        let luneDirectory =
            testsFile
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .appendingPathComponent("Lune", isDirectory: true)
        let enumerator = try #require(
            FileManager.default.enumerator(at: luneDirectory, includingPropertiesForKeys: nil)
        )
        var swiftFiles: [URL] = []
        var visitedCount = 0
        for case let fileURL as URL in enumerator {
            precondition(visitedCount < Self.filesMax, "ios/Lune file count exceeded bound")
            visitedCount += 1
            if fileURL.pathExtension == "swift" {
                swiftFiles.append(fileURL)
            }
        }
        swiftFiles.sort { $0.path < $1.path }
        try #require(!swiftFiles.isEmpty)

        var violations: [String] = []
        for fileURL in swiftFiles {
            let relativePath = fileURL.path.replacingOccurrences(
                of: luneDirectory.path + "/",
                with: ""
            )
            let source = try String(contentsOf: fileURL, encoding: .utf8)
            for line in OuterTouchTargetScanner.violations(in: source) {
                violations.append("\(relativePath):\(line)")
            }
        }
        #expect(violations.isEmpty, "Found outer .touchTarget() on Button: \(violations)")
    }
}
