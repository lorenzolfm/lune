import Foundation
import LunePhone
import Testing

@testable import Lune

@MainActor
struct PushDeepLinkTests {
    @Test func parsesValidApnsUserInfoIntoTerminalKey() throws {
        let userInfo: [AnyHashable: Any] = [
            "aps": [
                "alert": ["title": "lune: claude", "body": "Waiting on an answer"],
                "sound": "default",
            ],
            "lune": [
                "machine": "mac-mini",
                "terminal_id": 7,
                "terminal_made": "1234567890",
            ],
        ]

        let deepLink = try #require(PushDeepLink.parse(userInfo: userInfo))
        #expect(deepLink.machine == "mac-mini")
        #expect(deepLink.terminalId == 7)
        #expect(deepLink.terminalMade == 1_234_567_890)

        let terminal = try #require(deepLink.terminalKey())
        #expect(terminal.machine() == "mac-mini")
        #expect(terminal.visitKey() == "7-1234567890")
    }

    @Test func rejectsMissingOrMalformedApnsUserInfo() {
        #expect(PushDeepLink.parse(userInfo: [:]) == nil)
        #expect(PushDeepLink.parse(userInfo: ["lune": ["machine": "mac"]]) == nil)
        #expect(
            PushDeepLink.parse(userInfo: [
                "lune": [
                    "machine": "   ",
                    "terminal_id": 7,
                    "terminal_made": "100",
                ]
            ]) == nil)
        #expect(
            PushDeepLink.parse(userInfo: [
                "lune": [
                    "machine": "mac",
                    "terminal_id": 0,
                    "terminal_made": "100",
                ]
            ]) == nil)
        #expect(
            PushDeepLink.parse(userInfo: [
                "lune": [
                    "machine": "mac",
                    "terminal_id": 7,
                    "terminal_made": "not-a-number",
                ]
            ]) == nil)
    }

    @Test func formatsDeviceTokenDataAsLowercaseHex() {
        let data = Data([0x0a, 0xbc, 0x00, 0xff])
        #expect(PushDeepLink.hexToken(from: data) == "0abc00ff")
    }

    @Test func coldLaunchDeepLinkQueuesUntilModelReadyThenPushesAgentSession() throws {
        let deepLink = PushDeepLink(machine: "mac-mini", terminalId: 12, terminalMade: 987_654)
        let router = PushRouter()
        router.selectedTab = .flows

        router.route(deepLink, hasModel: false)
        #expect(router.pendingDeepLink == deepLink)
        #expect(router.inboxPath.isEmpty)
        #expect(router.selectedTab == .flows)

        let opened = try #require(router.consumePendingIfReady(hasModel: true))
        #expect(router.pendingDeepLink == nil)
        #expect(router.selectedTab == .inbox)
        #expect(router.inboxPath.count == 1)
        #expect(opened.machine() == "mac-mini")
        #expect(opened.visitKey() == "12-987654")
        #expect(router.lastOpenedTerminal == opened)
    }

    @Test func foregroundTapNavigatesImmediatelyWhenModelReady() throws {
        let deepLink = PushDeepLink(machine: "vps", terminalId: 4, terminalMade: 555)
        let router = PushRouter()
        router.selectedTab = .work

        router.route(deepLink, hasModel: true)
        #expect(router.pendingDeepLink == nil)
        #expect(router.selectedTab == .inbox)
        #expect(router.inboxPath.count == 1)
        let opened = try #require(router.lastOpenedTerminal)
        #expect(opened.machine() == "vps")
        #expect(opened.visitKey() == "4-555")
    }
}
