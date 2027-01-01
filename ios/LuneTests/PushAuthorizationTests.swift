import Foundation
import LunePhone
import Observation
import SwiftUI
import Testing
import UIKit
import UserNotifications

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

private struct StubAuthorizationError: Error {}

@MainActor
struct PushAuthorizationTests {
    @Test func deferredAuthorizationRequestsOnceRecoversFromErrorAndDetectsSettingsEnable() async {
        var promptCount = 0
        var registerCount = 0
        let settingsStatus = LockedBox<UNAuthorizationStatus>(.denied)
        var outcomes: [Result<Bool, Error>] = [
            .failure(StubAuthorizationError()),
            .success(false),
        ]

        let delegate = LuneAppDelegate(
            requestAuthorization: {
                promptCount += 1
                return try outcomes.removeFirst().get()
            },
            currentAuthorizationStatus: {
                settingsStatus.withLock { $0 }
            },
            registerRemoteNotifications: {
                registerCount += 1
            }
        )

        #expect(delegate.authorizationState == .idle)
        #expect(promptCount == 0)
        #expect(registerCount == 0)

        let firstTask = delegate.requestAuthorizationIfNeeded()
        #expect(delegate.authorizationState == .requesting)
        #expect(delegate.requestAuthorizationIfNeeded() == nil)
        await firstTask?.value
        #expect(promptCount == 1)
        #expect(registerCount == 0)
        #expect(delegate.authorizationState == .idle)

        let retryTask = delegate.syncAuthorizationWhenActive()
        await retryTask?.value
        #expect(promptCount == 2)
        #expect(registerCount == 0)
        #expect(delegate.authorizationState == .denied)

        let stillDeniedTask = delegate.syncAuthorizationWhenActive()
        await stillDeniedTask?.value
        #expect(promptCount == 2)
        #expect(registerCount == 0)
        #expect(delegate.authorizationState == .denied)

        settingsStatus.withLock { $0 = .authorized }
        let enabledTask = delegate.syncAuthorizationWhenActive()
        await enabledTask?.value
        #expect(promptCount == 2)
        #expect(registerCount == 1)
        #expect(delegate.authorizationState == .granted)

        #expect(delegate.syncAuthorizationWhenActive() == nil)
        #expect(registerCount == 1)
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
                .session(sampleTerminalKey(machine: "mac-mini", id: 5, made: 500))))
        let deepLink = try #require(
            PushDeepLink.terminal(machine: "mac-mini", terminalId: 6, terminalMade: 600))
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
