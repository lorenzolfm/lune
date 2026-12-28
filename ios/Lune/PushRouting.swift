import Foundation
import LunePhone
import Observation
import SwiftUI
import UIKit
import UserNotifications

enum PushRouteOutcome {
    case terminal(TerminalKey)
    case flows
}

@Observable
@MainActor
final class PushRouter {
    var selectedTab: MainTab = .inbox
    var inboxPath: [InboxRoute] = []
    var flowsPath = NavigationPath()
    private(set) var pendingDeepLink: PushDeepLink?
    private(set) var routeSequence: UInt64 = 0
    @ObservationIgnored private var resolveTerminal: (PushDeepLink.Terminal) -> TerminalKey?

    init(
        resolveTerminal: @escaping (PushDeepLink.Terminal) -> TerminalKey? = { $0.terminalKey() }
    ) {
        self.resolveTerminal = resolveTerminal
    }

    func setResolver(_ resolver: @escaping (PushDeepLink.Terminal) -> TerminalKey?) {
        resolveTerminal = resolver
    }

    func route(_ deepLink: PushDeepLink, hasModel: Bool) {
        pendingDeepLink = deepLink
        if hasModel {
            _ = consumePendingIfReady(hasModel: true)
        }
    }

    @discardableResult
    func consumePendingIfReady(hasModel: Bool) -> PushRouteOutcome? {
        guard hasModel, let deepLink = pendingDeepLink else { return nil }
        pendingDeepLink = nil
        switch deepLink {
        case .terminal(let terminalLink):
            guard let terminal = resolveTerminal(terminalLink) else { return nil }
            selectedTab = .inbox
            inboxPath = [.agent(terminal, initialMode: .summary)]
            routeSequence &+= 1
            return .terminal(terminal)
        case .flowPaused:
            selectedTab = .flows
            inboxPath.removeAll()
            flowsPath = NavigationPath()
            routeSequence &+= 1
            return .flows
        }
    }

    @discardableResult
    func openInboxTerminal(_ destination: InboxTerminalDestination) -> Bool {
        guard inboxPath.isEmpty else { return false }
        inboxPath.append(destination.inboxRoute)
        return true
    }

    func resetNavigation() {
        selectedTab = .inbox
        inboxPath.removeAll()
        flowsPath = NavigationPath()
    }
}

enum PushAuthorizationState: Equatable {
    case idle
    case requesting
    case granted
    case denied
}

@MainActor
final class LuneAppDelegate: NSObject, UIApplicationDelegate, UNUserNotificationCenterDelegate {
    typealias RequestAuthorization = @MainActor () async throws -> Bool
    typealias CurrentAuthorizationStatus = @MainActor () async -> UNAuthorizationStatus
    typealias RegisterRemoteNotifications = @MainActor () -> Void

    private weak var luned: Luned?
    private weak var pushRouter: PushRouter?
    private var pendingToken: String?
    private var pendingDeepLink: PushDeepLink?
    private(set) var authorizationState: PushAuthorizationState = .idle
    private let requestAuthorization: RequestAuthorization
    private let currentAuthorizationStatus: CurrentAuthorizationStatus
    private let registerRemoteNotifications: RegisterRemoteNotifications

    override convenience init() {
        self.init(
            requestAuthorization: {
                try await UNUserNotificationCenter.current()
                    .requestAuthorization(options: [.alert, .sound, .badge])
            },
            currentAuthorizationStatus: {
                await UNUserNotificationCenter.current().notificationSettings().authorizationStatus
            },
            registerRemoteNotifications: {
                UIApplication.shared.registerForRemoteNotifications()
            }
        )
    }

    init(
        requestAuthorization: @escaping RequestAuthorization,
        currentAuthorizationStatus: @escaping CurrentAuthorizationStatus,
        registerRemoteNotifications: @escaping RegisterRemoteNotifications
    ) {
        self.requestAuthorization = requestAuthorization
        self.currentAuthorizationStatus = currentAuthorizationStatus
        self.registerRemoteNotifications = registerRemoteNotifications
        super.init()
    }

    private static var pushEnvironment: PushEnvironment {
        let data = Bundle.main.url(forResource: "embedded", withExtension: "mobileprovision")
            .flatMap { try? Data(contentsOf: $0) }
        return PushDeepLink.pushEnvironment(fromProvisioningData: data)
    }

    func attach(luned: Luned, pushRouter: PushRouter) {
        self.luned = luned
        self.pushRouter = pushRouter
        if let token = pendingToken {
            pendingToken = nil
            luned.setPushToken(token, environment: Self.pushEnvironment)
        }
        if let deepLink = pendingDeepLink {
            pendingDeepLink = nil
            pushRouter.route(deepLink, hasModel: luned.hasModel)
        }
    }

    func application(
        _ application: UIApplication,
        didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        UNUserNotificationCenter.current().delegate = self
        return true
    }

    @discardableResult
    func requestAuthorizationIfNeeded() -> Task<Void, Never>? {
        guard authorizationState == .idle else { return nil }
        authorizationState = .requesting
        return Task { [weak self] in
            guard let self else { return }
            do {
                let granted = try await self.requestAuthorization()
                if granted {
                    self.authorizationState = .granted
                    self.registerRemoteNotifications()
                } else {
                    self.authorizationState = .denied
                }
            } catch {
                self.authorizationState = .idle
            }
        }
    }

    @discardableResult
    func syncAuthorizationWhenActive() -> Task<Void, Never>? {
        switch authorizationState {
        case .idle:
            return requestAuthorizationIfNeeded()
        case .requesting, .granted:
            return nil
        case .denied:
            authorizationState = .requesting
            return Task { [weak self] in
                guard let self else { return }
                let status = await self.currentAuthorizationStatus()
                switch status {
                case .authorized, .provisional, .ephemeral:
                    self.authorizationState = .granted
                    self.registerRemoteNotifications()
                case .notDetermined:
                    self.authorizationState = .idle
                    _ = await self.requestAuthorizationIfNeeded()?.value
                case .denied:
                    self.authorizationState = .denied
                @unknown default:
                    self.authorizationState = .denied
                }
            }
        }
    }

    func application(
        _ application: UIApplication,
        didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data
    ) {
        let token = PushDeepLink.hexToken(from: deviceToken)
        guard !token.isEmpty else { return }
        if let luned {
            luned.setPushToken(token, environment: Self.pushEnvironment)
        } else {
            pendingToken = token
        }
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        [.banner, .sound, .badge]
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse
    ) async {
        let deepLink = PushDeepLink.parse(
            userInfo: response.notification.request.content.userInfo)
        if let deepLink {
            await MainActor.run {
                self.deliver(deepLink)
            }
        }
    }

    private func deliver(_ deepLink: PushDeepLink) {
        if let pushRouter {
            pushRouter.route(deepLink, hasModel: luned?.hasModel ?? false)
        } else {
            pendingDeepLink = deepLink
        }
    }
}

private struct DismissOnPushRouteModifier: ViewModifier {
    @Environment(PushRouter.self) private var pushRouter: PushRouter?
    let dismiss: () -> Void

    func body(content: Content) -> some View {
        content.onChange(of: pushRouter?.routeSequence) { previous, current in
            if previous != nil, current != nil {
                dismiss()
            }
        }
    }
}

extension View {
    func dismissOnPushRoute(perform dismiss: @escaping () -> Void) -> some View {
        modifier(DismissOnPushRouteModifier(dismiss: dismiss))
    }

    func dismissOnPushRoute(_ isPresented: Binding<Bool>) -> some View {
        dismissOnPushRoute { isPresented.wrappedValue = false }
    }

    func dismissOnPushRoute<Item>(_ item: Binding<Item?>) -> some View {
        dismissOnPushRoute { item.wrappedValue = nil }
    }
}
