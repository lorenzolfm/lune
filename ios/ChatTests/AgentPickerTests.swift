import XCTest

final class ChatTests: XCTestCase {
    @MainActor func testAgentPickerAndDraftIsolation() {
        let app = XCUIApplication()
        app.launchArguments = ["-host", "localhost"]
        app.launch()
        let chat = app.tabBars.buttons["Chat"]
        XCTAssertTrue(chat.waitForExistence(timeout: 12))
        chat.tap()
        XCTAssertTrue(app.buttons["Claude"].waitForExistence(timeout: 8))
        let screenshot = XCTAttachment(screenshot: app.screenshot())
        screenshot.name = "Chat"
        screenshot.lifetime = .keepAlways
        add(screenshot)
        for name in ["agy", "Pi", "Codex", "Claude"] {
            let item = app.buttons[name].firstMatch
            XCTAssertTrue(item.exists)
            item.tap()
            XCTAssertEqual(
                app.buttons["Choose agent and machine"].value as? String, name + ", localhost")
        }
        app.buttons["Codex"].firstMatch.tap()
        let field = app.textFields.firstMatch
        XCTAssertTrue(field.waitForExistence(timeout: 3))
        field.tap()
        field.typeText("draft for codex")
        app.buttons["Pi"].firstMatch.tap()
        XCTAssertNotEqual(field.value as? String, "draft for codex")
        app.buttons["Codex"].firstMatch.tap()
        XCTAssertEqual(field.value as? String, "draft for codex")
    }
}
