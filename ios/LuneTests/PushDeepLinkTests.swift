import Foundation
import LunePhone
import Observation
import SwiftUI
import Testing
import UIKit

@testable import Lune

@Observable
@MainActor
private final class PushDismissStage {
    var sheetPresented = true
    var item: String? = "draft"
    var actionDismissCount = 0
}

private struct PushDismissProbe: View {
    @Bindable var stage: PushDismissStage

    var body: some View {
        Color.clear
            .dismissOnPushRoute($stage.sheetPresented)
            .dismissOnPushRoute($stage.item)
            .dismissOnPushRoute {
                stage.actionDismissCount += 1
            }
    }
}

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
        #expect(router.inboxPath == [.agent(opened, initialMode: .summary)])
        #expect(opened.machine() == "mac-mini")
        #expect(opened.visitKey() == "12-987654")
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
        #expect(full.machine == "mac-mini")
        #expect(full.machineId == 0x00ab_cdef_0123_4567)
        #expect(full.target == .flowPaused(project: "lune", worktree: "/work/lune-fix"))
        #expect(full.project == "lune")
        #expect(full.worktree == "/work/lune-fix")
        #expect(full.terminalId == nil)
        #expect(full.terminalMade == nil)
        #expect(full.terminalKey() == nil)

        let minimalUserInfo: [AnyHashable: Any] = [
            "lune": [
                "kind": "flow_paused",
                "project": "   ",
            ]
        ]
        let minimal = try #require(PushDeepLink.parse(userInfo: minimalUserInfo))
        #expect(minimal.machine.isEmpty)
        #expect(minimal.target == .flowPaused(project: nil, worktree: nil))
        #expect(minimal.project == nil)
        #expect(minimal.worktree == nil)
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
        #expect(deepLink.target == .terminal(id: 9, made: 424_242))
        #expect(deepLink.terminalId == 9)
        #expect(deepLink.terminalMade == 424_242)
    }
}

extension PushDeepLinkTests {
    @Test func foregroundFlowPausedTapSwitchesToFlowsAndClearsInboxPath() throws {
        let terminalLink = try #require(
            PushDeepLink(machine: "mac-mini", terminalId: 4, terminalMade: 555))
        let flowLink = PushDeepLink.flowPaused(
            machine: "mac-mini", project: "lune", worktree: "/work/lune-fix")
        let router = PushRouter()
        router.route(terminalLink, hasModel: true)
        #expect(router.selectedTab == .inbox)
        #expect(router.inboxPath.count == 1)
        #expect(router.routeSequence == 1)

        router.route(flowLink, hasModel: true)
        #expect(router.pendingDeepLink == nil)
        #expect(router.selectedTab == .flows)
        #expect(router.inboxPath.isEmpty)
        #expect(router.routeSequence == 2)
    }

    @Test func coldLaunchFlowPausedDeepLinkQueuesUntilModelReady() {
        let flowLink = PushDeepLink.flowPaused(
            machine: "mac-mini", project: "lune", worktree: "/work/lune-fix")
        let router = PushRouter()
        router.selectedTab = .inbox

        router.route(flowLink, hasModel: false)
        #expect(router.pendingDeepLink == flowLink)
        #expect(router.selectedTab == .inbox)
        #expect(router.routeSequence == 0)

        let opened = router.consumePendingIfReady(hasModel: true)
        #expect(opened == nil)
        #expect(router.pendingDeepLink == nil)
        #expect(router.selectedTab == .flows)
        #expect(router.inboxPath.isEmpty)
        #expect(router.routeSequence == 1)
    }

    @Test func pushDeepLinkResetsExistingInboxTerminalPathAndAllowsSubsequentPush() throws {
        let router = PushRouter()
        let firstKey = FakeTerminalKey(machine: "mac-mini", visitKey: "1-100")
        let secondKey = FakeTerminalKey(machine: "mac-mini", visitKey: "2-200")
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
            PushDeepLink(machine: "mac-mini", terminalId: 9, terminalMade: 900))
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

    @Test func resetNavigationClearsInboxPathAndTabWithoutDroppingPendingDeepLink() throws {
        let router = PushRouter()
        let destination = InboxTerminalDestination.session(
            FakeTerminalKey(machine: "mac-mini", visitKey: "3-300"))
        let pending = try #require(
            PushDeepLink(machine: "mac-mini", terminalId: 8, terminalMade: 800))

        router.selectedTab = .flows
        #expect(router.openInboxTerminal(destination))
        router.route(pending, hasModel: false)

        router.resetNavigation()
        #expect(router.selectedTab == .inbox)
        #expect(router.inboxPath.isEmpty)
        #expect(router.pendingDeepLink == pending)
    }

    @Test func dismissOnPushRouteClearsPresentedModalsAndSurvivesMissingRouter() async throws {
        let scene = try #require(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.isHidden = false
        defer { window.isHidden = true }

        let router = PushRouter()
        let stage = PushDismissStage()
        window.rootViewController = UIHostingController(
            rootView: PushDismissProbe(stage: stage).environment(router))
        try await Task.sleep(for: .milliseconds(50))

        #expect(
            router.openInboxTerminal(
                .session(FakeTerminalKey(machine: "mac-mini", visitKey: "5-500"))))
        let deepLink = try #require(
            PushDeepLink(machine: "mac-mini", terminalId: 6, terminalMade: 600))
        router.route(deepLink, hasModel: false)
        try await Task.sleep(for: .milliseconds(50))
        #expect(stage.sheetPresented)
        #expect(stage.item == "draft")
        #expect(stage.actionDismissCount == 0)

        #expect(router.consumePendingIfReady(hasModel: true) != nil)
        for _ in 0..<50
        where stage.sheetPresented || stage.item != nil || stage.actionDismissCount == 0 {
            try await Task.sleep(for: .milliseconds(10))
        }
        #expect(!stage.sheetPresented)
        #expect(stage.item == nil)
        #expect(stage.actionDismissCount == 1)

        let unattached = PushDismissStage()
        window.rootViewController = UIHostingController(
            rootView: PushDismissProbe(stage: unattached))
        try await Task.sleep(for: .milliseconds(50))
        #expect(unattached.sheetPresented)
        #expect(unattached.item == "draft")
        #expect(unattached.actionDismissCount == 0)
    }
}
