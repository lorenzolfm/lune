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
        guard case .terminal(let link) = deepLink else {
            Issue.record("expected terminal deep link")
            return
        }
        #expect(link.machine == "mac-mini")
        #expect(link.machineId == 0x00ab_cdef_0123_4567)
        #expect(link.terminalId == 7)
        #expect(link.terminalMade == 1_234_567_890)
        #expect(link.visitKey == "7-1234567890")

        let terminal = try #require(link.terminalKey())
        #expect(terminal.machine() == "mac-mini")
        #expect(terminal.visitKey() == "7-1234567890")
    }

    @Test func rejectsMissingEmptyOrInvalidDeepLinkValues() {
        #expect(
            PushDeepLink.Terminal(machine: "   ", terminalId: 7, terminalMade: 100) == nil)
        #expect(
            PushDeepLink.Terminal(machine: "mac", terminalId: 0, terminalMade: 100) == nil)
        #expect(
            PushDeepLink.Terminal(
                machine: "mac", machineId: 0, terminalId: 7, terminalMade: 100) == nil)
        #expect(PushDeepLink.FlowPaused(machine: "mac", machineId: 0) == nil)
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

    @Test func rejectsUnknownOrMalformedKindEvenWithTerminalFields() {
        let baseTerminal: [AnyHashable: Any] = [
            "machine": "mac-mini",
            "terminal_id": 7,
            "terminal_made": "100",
        ]
        for badKind in ["flow_done", "   ", "", 42, true, NSNull()] as [Any] {
            var lune = baseTerminal
            lune["kind"] = badKind
            #expect(PushDeepLink.parse(userInfo: ["lune": lune]) == nil)
        }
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
            PushDeepLink.terminal(machine: "mac-mini", terminalId: 12, terminalMade: 987_654))
        let router = PushRouter()
        router.selectedTab = .flows

        router.route(deepLink, hasModel: false)
        #expect(router.pendingDeepLink == deepLink)
        #expect(router.inboxPath.isEmpty)
        #expect(router.selectedTab == .flows)
        #expect(router.routeSequence == 0)

        let outcome = try #require(router.consumePendingIfReady(hasModel: true))
        guard case .terminal(let opened) = outcome else {
            Issue.record("expected terminal route outcome")
            return
        }
        #expect(router.pendingDeepLink == nil)
        #expect(router.selectedTab == .inbox)
        #expect(router.inboxPath == [.agent(opened, initialMode: .summary)])
        #expect(opened.machine() == "mac-mini")
        #expect(opened.visitKey() == "12-987654")
        #expect(router.routeSequence == 1)
    }

    @Test func foregroundTapUsesResolverToRemapMachineHost() throws {
        let deepLink = try #require(
            PushDeepLink.terminal(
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
        guard case .agent(let opened, initialMode: .summary)? = router.inboxPath.first else {
            Issue.record("expected summary agent route on inboxPath")
            return
        }
        #expect(opened.machine() == "100.64.1.5")
        #expect(opened.visitKey() == "4-555")
        #expect(router.routeSequence == 1)
    }

    @Test func parsesFlowPausedApnsUserInfoWithAndWithoutMetadata() throws {
        let fullUserInfo: [AnyHashable: Any] = [
            "lune": [
                "kind": "flow_paused",
                "machine": "mac-mini",
                "machine_id": "00abcdef01234567",
                "project": "lune",
                "worktree": "/work/lune-fix",
            ]
        ]
        let full = try #require(PushDeepLink.parse(userInfo: fullUserInfo))
        guard case .flowPaused(let fullFlow) = full else {
            Issue.record("expected flowPaused deep link")
            return
        }
        #expect(fullFlow.machine == "mac-mini")
        #expect(fullFlow.machineId == 0x00ab_cdef_0123_4567)
        #expect(fullFlow.project == "lune")
        #expect(fullFlow.worktree == "/work/lune-fix")

        let minimalUserInfo: [AnyHashable: Any] = [
            "lune": [
                "kind": "flow_paused",
                "machine": "   ",
                "project": "   ",
            ]
        ]
        let minimal = try #require(PushDeepLink.parse(userInfo: minimalUserInfo))
        guard case .flowPaused(let minimalFlow) = minimal else {
            Issue.record("expected minimal flowPaused deep link")
            return
        }
        #expect(minimalFlow.machine == nil)
        #expect(minimalFlow.machineId == nil)
        #expect(minimalFlow.project == nil)
        #expect(minimalFlow.worktree == nil)
    }

    @Test func parsesAgentWaitingKindIntoTerminalDeepLink() throws {
        let userInfo: [AnyHashable: Any] = [
            "lune": [
                "kind": "agent_waiting",
                "machine": "mac-mini",
                "terminal_id": 9,
                "terminal_made": "424242",
                "project": "lune",
            ]
        ]
        let deepLink = try #require(PushDeepLink.parse(userInfo: userInfo))
        guard case .terminal(let link) = deepLink else {
            Issue.record("expected terminal deep link")
            return
        }
        #expect(link.machine == "mac-mini")
        #expect(link.terminalId == 9)
        #expect(link.terminalMade == 424_242)
    }
}

extension PushDeepLinkTests {
    @Test func foregroundFlowPausedTapSwitchesToFlowsAndClearsInboxAndFlowsPaths() throws {
        let terminalLink = try #require(
            PushDeepLink.terminal(machine: "mac-mini", terminalId: 4, terminalMade: 555))
        let flowLink = try #require(
            PushDeepLink.flowPaused(
                machine: "mac-mini", project: "lune", worktree: "/work/lune-fix"))
        let router = PushRouter()
        router.flowsPath.append("stale-flow-detail")
        router.route(terminalLink, hasModel: true)
        #expect(router.selectedTab == .inbox)
        #expect(router.inboxPath.count == 1)
        #expect(router.flowsPath.count == 1)
        #expect(router.routeSequence == 1)

        router.route(flowLink, hasModel: true)
        #expect(router.pendingDeepLink == nil)
        #expect(router.selectedTab == .flows)
        #expect(router.inboxPath.isEmpty)
        #expect(router.flowsPath.isEmpty)
        #expect(router.routeSequence == 2)
    }

    @Test func coldLaunchFlowPausedDeepLinkQueuesUntilModelReady() throws {
        let flowLink = try #require(
            PushDeepLink.flowPaused(
                machine: "mac-mini", project: "lune", worktree: "/work/lune-fix"))
        let router = PushRouter()
        router.selectedTab = .inbox
        router.flowsPath.append("stale-flow-detail")

        router.route(flowLink, hasModel: false)
        #expect(router.pendingDeepLink == flowLink)
        #expect(router.selectedTab == .inbox)
        #expect(router.routeSequence == 0)

        let outcome = try #require(router.consumePendingIfReady(hasModel: true))
        guard case .flows = outcome else {
            Issue.record("expected flows route outcome")
            return
        }
        #expect(router.pendingDeepLink == nil)
        #expect(router.selectedTab == .flows)
        #expect(router.inboxPath.isEmpty)
        #expect(router.flowsPath.isEmpty)
        #expect(router.routeSequence == 1)
    }

    @Test func pushDeepLinkResetsExistingInboxTerminalPathAndAllowsSubsequentPush() throws {
        let router = PushRouter()
        let firstKey = sampleTerminalKey(machine: "mac-mini", id: 1, made: 100)
        let secondKey = sampleTerminalKey(machine: "mac-mini", id: 2, made: 200)
        let first = InboxTerminalDestination.session(firstKey)
        let second = InboxTerminalDestination.session(secondKey)

        #expect(router.openInboxTerminal(first))
        #expect(router.inboxPath.count == 1)
        if case .agent(let initial, initialMode: .terminal)? = router.inboxPath.first {
            #expect(initial === firstKey)
        } else {
            Issue.record("expected terminal-mode agent route before push")
        }
        #expect(router.routeSequence == 0)

        let deepLink = try #require(
            PushDeepLink.terminal(machine: "mac-mini", terminalId: 9, terminalMade: 900))
        router.route(deepLink, hasModel: true)
        #expect(router.selectedTab == .inbox)
        #expect(router.inboxPath.count == 1)
        guard case .agent(let opened, initialMode: .summary)? = router.inboxPath.first else {
            Issue.record("expected push route to replace inboxPath with summary agent route")
            return
        }
        #expect(opened.machine() == "mac-mini")
        #expect(opened.visitKey() == "9-900")
        #expect(router.routeSequence == 1)

        router.inboxPath.removeLast()
        #expect(router.inboxPath.isEmpty)
        #expect(router.openInboxTerminal(second))
        #expect(router.inboxPath.count == 1)
        if case .agent(let next, initialMode: .terminal)? = router.inboxPath.first {
            #expect(next === secondKey)
        } else {
            Issue.record("expected subsequent terminal-mode agent route on inboxPath")
        }
        #expect(router.routeSequence == 1)
    }

    @Test func resetNavigationClearsInboxAndFlowsPathsWithoutDroppingPendingDeepLink() throws {
        let router = PushRouter()
        let destination = InboxTerminalDestination.session(
            sampleTerminalKey(machine: "mac-mini", id: 3, made: 300))
        let pending = try #require(
            PushDeepLink.terminal(machine: "mac-mini", terminalId: 8, terminalMade: 800))

        router.selectedTab = .flows
        router.flowsPath.append("stale-flow-detail")
        #expect(router.openInboxTerminal(destination))
        router.route(pending, hasModel: false)

        router.resetNavigation()
        #expect(router.selectedTab == .inbox)
        #expect(router.inboxPath.isEmpty)
        #expect(router.flowsPath.isEmpty)
        #expect(router.pendingDeepLink == pending)
    }
}
