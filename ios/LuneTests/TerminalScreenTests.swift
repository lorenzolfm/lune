import LunePhone
import SwiftUI
import Testing
import UIKit

@testable import Lune

@MainActor
@Observable
private final class Stage {
    var isActive = true
    var height: CGFloat = 600
    var viewport: TerminalSize?
    var laidOut: CGFloat = 0
}

private struct Staged: View {
    @Bindable var stage: Stage
    @State private var textSize = TerminalTextSize.automatic
    @State private var typing = false

    var body: some View {
        TerminalScreen(
            grid: TerminalGrid(
                width: 4, rows: [Row(runs: [], text: "")], cursor: nil, scrolledBack: 0,
                scrollback: 0, foreground: Rgb(red: 255, green: 255, blue: 255),
                background: Rgb(red: 0, green: 0, blue: 0)),
            font: TerminalFont(dynamicTypeSize: .large), textSize: $textSize, typing: $typing,
            viewport: $stage.viewport, holdingSize: false, isActive: stage.isActive, input: nil
        )
        .onGeometryChange(for: CGFloat.self) {
            $0.size.height
        } action: {
            stage.laidOut = $0
        }
        .frame(width: 300, height: stage.height)
        .environment(AnnouncementBus(deliver: { _ in }))
    }
}

@MainActor
struct TerminalScreenTests {
    private static let waitsMax = 200

    private func until(_ reached: () -> Bool) async throws {
        for _ in 0..<TerminalScreenTests.waitsMax where !reached() {
            try await Task.sleep(for: .milliseconds(10))
        }
        try #require(reached())
    }

    @Test func aHiddenTerminalKeepsTheSizeItWasShownAt() async throws {
        let scene = try #require(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let stage = Stage()
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(rootView: Staged(stage: stage))
        window.isHidden = false
        defer { window.isHidden = true }

        try await until { stage.laidOut == 600 && stage.viewport != nil }
        let tall = try #require(stage.viewport)

        stage.isActive = false
        stage.height = 300
        try await until { stage.laidOut == 300 }
        #expect(stage.viewport == tall)

        stage.isActive = true
        try await until { stage.viewport != tall }
        let short = try #require(stage.viewport)
        #expect(short.rows() < tall.rows())
        #expect(short.columns() == tall.columns())

        stage.isActive = false
        stage.viewport = nil
        stage.height = 600
        try await until { stage.laidOut == 600 }
        #expect(stage.viewport == nil)

        stage.isActive = true
        try await until { stage.viewport != nil }
        #expect(stage.viewport == tall)
    }
}
