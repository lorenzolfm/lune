import Foundation
import LunePhone
import Observation
import SwiftUI
import UIKit
import UserNotifications

enum MainTab: Hashable {
    case inbox
    case work
    case flows
    case usage
}

struct PushDeepLink: Equatable, Sendable {
    let machine: String
    let terminalId: UInt32
    let terminalMade: UInt64

    nonisolated static func parse(userInfo: [AnyHashable: Any]) -> PushDeepLink? {
        guard let lune = userInfo["lune"] as? [AnyHashable: Any] else {
            return nil
        }
        guard let rawMachine = lune["machine"] as? String else {
            return nil
        }
        let machine = rawMachine.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !machine.isEmpty else {
            return nil
        }
        guard let terminalId = parseUInt32(lune["terminal_id"]), terminalId > 0 else {
            return nil
        }
        guard let terminalMade = parseUInt64(lune["terminal_made"]) else {
            return nil
        }
        return PushDeepLink(machine: machine, terminalId: terminalId, terminalMade: terminalMade)
    }

    nonisolated static func hexToken(from deviceToken: Data) -> String {
        deviceToken.map { String(format: "%02x", $0) }.joined()
    }

    func terminalKey() -> TerminalKey? {
        terminalKeyFromParts(machine: machine, id: terminalId, madeNanos: terminalMade)
    }

    private nonisolated static func parseUInt32(_ value: Any?) -> UInt32? {
        if let number = value as? UInt32 {
            return number
        }
        if let number = value as? Int, number > 0, let parsed = UInt32(exactly: number) {
            return parsed
        }
        if let number = value as? NSNumber {
            let value64 = number.int64Value
            if value64 > 0, let parsed = UInt32(exactly: value64) {
                return parsed
            }
            return nil
        }
        if let text = value as? String {
            return UInt32(text.trimmingCharacters(in: .whitespacesAndNewlines))
        }
        return nil
    }

    private nonisolated static func parseUInt64(_ value: Any?) -> UInt64? {
        if let text = value as? String {
            return UInt64(text.trimmingCharacters(in: .whitespacesAndNewlines))
        }
        if let number = value as? UInt64 {
            return number
        }
        if let number = value as? Int, number >= 0 {
            return UInt64(number)
        }
        if let number = value as? NSNumber {
            let value64 = number.int64Value
            return value64 >= 0 ? UInt64(value64) : nil
        }
        return nil
    }
}

@Observable
@MainActor
final class PushRouter {
    var selectedTab: MainTab = .inbox
    var inboxPath = NavigationPath()
    private(set) var pendingDeepLink: PushDeepLink?
    private(set) var lastOpenedTerminal: TerminalKey?
    @ObservationIgnored private let resolveTerminal: (PushDeepLink) -> TerminalKey?

    init(resolveTerminal: @escaping (PushDeepLink) -> TerminalKey? = { $0.terminalKey() }) {
        self.resolveTerminal = resolveTerminal
    }

    func route(_ deepLink: PushDeepLink, hasModel: Bool) {
        pendingDeepLink = deepLink
        if hasModel {
            _ = consumePendingIfReady(hasModel: true)
        }
    }

    @discardableResult
    func consumePendingIfReady(hasModel: Bool) -> TerminalKey? {
        guard hasModel, let deepLink = pendingDeepLink else {
            return nil
        }
        pendingDeepLink = nil
        guard let terminal = resolveTerminal(deepLink) else {
            return nil
        }
        selectedTab = .inbox
        inboxPath = NavigationPath()
        inboxPath.append(terminal)
        lastOpenedTerminal = terminal
        return terminal
    }
}

@MainActor
final class LuneAppDelegate: NSObject, UIApplicationDelegate, UNUserNotificationCenterDelegate {
    private weak var luned: Luned?
    private weak var pushRouter: PushRouter?
    private var pendingToken: String?
    private var pendingDeepLink: PushDeepLink?

    private static var pushEnvironment: PushEnvironment {
        #if DEBUG
            return .sandbox
        #else
            return .production
        #endif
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
        let center = UNUserNotificationCenter.current()
        center.delegate = self
        Task {
            let granted =
                (try? await center.requestAuthorization(options: [.alert, .sound, .badge]))
                ?? false
            if granted {
                UIApplication.shared.registerForRemoteNotifications()
            }
        }
        return true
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
