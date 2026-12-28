import Foundation
import LunePhone
import SwiftUI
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
                "machine_id": "00abcdef01234567",
                "terminal_id": 7,
                "terminal_made": "1234567890",
            ],
        ]

        let deepLink = try #require(PushDeepLink.parse(userInfo: userInfo))
        #expect(deepLink.machine == "mac-mini")
        #expect(deepLink.machineId == 0x00ab_cdef_0123_4567)
        #expect(deepLink.terminalId == 7)
        #expect(deepLink.terminalMade == 1_234_567_890)

        let terminal = try #require(deepLink.terminalKey())
        #expect(terminal.machine() == "mac-mini")
        #expect(terminal.visitKey() == "7-1234567890")
    }

    @Test func rejectsMissingOrEmptyApnsUserInfo() {
        #expect(PushDeepLink(machine: "   ", terminalId: 7, terminalMade: 100) == nil)
        #expect(PushDeepLink(machine: "mac", terminalId: 0, terminalMade: 100) == nil)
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
    }

    @Test func rejectsMalformedNumbersAndBooleansInApnsUserInfo() {
        #expect(
            PushDeepLink.parse(userInfo: [
                "lune": [
                    "machine": "mac",
                    "terminal_id": true,
                    "terminal_made": "100",
                ]
            ]) == nil)
        #expect(
            PushDeepLink.parse(userInfo: [
                "lune": [
                    "machine": "mac",
                    "terminal_id": 1.5,
                    "terminal_made": "100",
                ]
            ]) == nil)
        #expect(
            PushDeepLink.parse(userInfo: [
                "lune": [
                    "machine": "mac",
                    "terminal_id": 7,
                    "terminal_made": true,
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

    @Test func detectsPushEnvironmentFromProvisioningProfile() {
        let devPlist = Data(
            """
            CMS-HEADER<plist version="1.0"><dict><key>Entitlements</key><dict><key>aps-environment</key><string>development</string></dict></dict></plist>CMS-TAIL
            """.utf8)
        let prodPlist = Data(
            """
            CMS-HEADER<plist version="1.0"><dict><key>Entitlements</key><dict><key>aps-environment</key><string>production</string></dict></dict></plist>CMS-TAIL
            """.utf8)
        #expect(PushDeepLink.pushEnvironment(fromProvisioningData: devPlist) == .sandbox)
        #expect(PushDeepLink.pushEnvironment(fromProvisioningData: prodPlist) == .production)
    }

    @Test func formatsDeviceTokenDataAsLowercaseHex() {
        let data = Data([0x0a, 0xbc, 0x00, 0xff])
        #expect(PushDeepLink.hexToken(from: data) == "0abc00ff")
    }

    @Test func coldLaunchDeepLinkQueuesUntilModelReadyThenPushesAgentSession() throws {
        let deepLink = try #require(
            PushDeepLink(machine: "mac-mini", terminalId: 12, terminalMade: 987_654))
        let router = PushRouter()
        router.selectedTab = .flows

        router.route(deepLink, hasModel: false)
        #expect(router.pendingDeepLink == deepLink)
        #expect(router.inboxPath.isEmpty)
        #expect(router.selectedTab == .flows)
        #expect(router.routeSequence == 0)

        let opened = try #require(router.consumePendingIfReady(hasModel: true))
        #expect(router.pendingDeepLink == nil)
        #expect(router.selectedTab == .inbox)
        #expect(router.inboxPath.count == 1)
        #expect(opened.machine() == "mac-mini")
        #expect(opened.visitKey() == "12-987654")
        #expect(router.lastOpenedTerminal == opened)
        #expect(router.routeSequence == 1)
    }

    @Test func foregroundTapUsesResolverToRemapMachineHost() throws {
        let deepLink = try #require(
            PushDeepLink(
                machine: "mac-mini",
                machineId: 0x00ab_cdef_0123_4567,
                terminalId: 4,
                terminalMade: 555))
        let router = PushRouter { link in
            link.terminalKey(on: "100.64.1.5")
        }
        router.selectedTab = .work

        router.route(deepLink, hasModel: true)
        #expect(router.pendingDeepLink == nil)
        #expect(router.selectedTab == .inbox)
        #expect(router.inboxPath.count == 1)
        let opened = try #require(router.lastOpenedTerminal)
        #expect(opened.machine() == "100.64.1.5")
        #expect(opened.visitKey() == "4-555")
        #expect(router.routeSequence == 1)
    }

    @Test func pushDeepLinkResetsInboxTerminalPathAndAllowsSubsequentInboxTerminalPush() throws {
        let router = PushRouter()
        let firstTerminal = try #require(
            PushDeepLink(machine: "mac-mini", terminalId: 2, terminalMade: 200)?.terminalKey())
        let nextTerminal = try #require(
            PushDeepLink(machine: "mac-mini", terminalId: 10, terminalMade: 1000)?.terminalKey())
        let deepLink = try #require(
            PushDeepLink(machine: "mac-mini", terminalId: 9, terminalMade: 900))

        #expect(router.openInboxTerminal(.session(firstTerminal)))
        #expect(router.inboxPath.count == 1)
        #expect(router.routeSequence == 0)

        router.route(deepLink, hasModel: true)
        #expect(router.selectedTab == .inbox)
        #expect(router.inboxPath.count == 1)
        let opened = try #require(router.lastOpenedTerminal)
        #expect(opened.machine() == "mac-mini")
        #expect(opened.visitKey() == "9-900")
        #expect(router.routeSequence == 1)

        router.inboxPath = NavigationPath()
        #expect(router.inboxPath.isEmpty)
        #expect(router.openInboxTerminal(.session(nextTerminal)))
        #expect(router.inboxPath.count == 1)
        #expect(router.routeSequence == 1)
    }
}
