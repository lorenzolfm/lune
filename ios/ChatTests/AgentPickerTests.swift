import XCTest

final class ChatTests: XCTestCase {
    @MainActor func testAskFromEveryTab() {
        let app = XCUIApplication()
        app.launchArguments = ["-host", "localhost"]
        app.launch()
        for tab in ["Inbox", "Work", "Flows", "Usage"] {
            let button = app.tabBars.buttons[tab]
            XCTAssertTrue(button.waitForExistence(timeout: 12))
            button.tap()
            XCTAssertTrue(app.navigationBars[tab].waitForExistence(timeout: 5))
            app.navigationBars.buttons["Ask"].tap()
            XCTAssertTrue(app.buttons["Choose agent and machine"].waitForExistence(timeout: 5))
            app.navigationBars.buttons["Done"].tap()
        }
    }

    @MainActor func testAgentPickerAndDraftIsolation() {
        let app = XCUIApplication()
        app.launchArguments = ["-host", "localhost"]
        app.launch()
        let ask = app.navigationBars.buttons["Ask"]
        XCTAssertTrue(ask.waitForExistence(timeout: 12))
        ask.tap()
        XCTAssertTrue(app.buttons["Claude"].waitForExistence(timeout: 8))
        let screenshot = XCTAttachment(screenshot: app.screenshot())
        screenshot.name = "Chat"
        screenshot.lifetime = .keepAlways
        add(screenshot)
        for name in ["agy", "Pi", "Codex", "Claude"] {
            let item = app.buttons[name].firstMatch
            XCTAssertTrue(item.exists)
            item.tap()
            let expected = [
                "\(name), localhost",
                "\(name), localhost, reaching",
                "\(name), localhost, offline",
            ]
            let actual = app.buttons["Choose agent and machine"].value as? String ?? ""
            XCTAssertTrue(expected.contains(actual), "unexpected selector value: \(actual)")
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
        app.navigationBars.buttons["Done"].tap()
        app.tabBars.buttons["Usage"].tap()
        ask.tap()
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        XCTAssertEqual(field.value as? String, "draft for codex")
    }
}
