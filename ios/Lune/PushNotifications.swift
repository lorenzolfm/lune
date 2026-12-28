import CoreFoundation
import Foundation
import LunePhone
import Observation
import SwiftUI
import UIKit
import UserNotifications

enum MainTab: Hashable {
    case inbox, work, flows, usage
}

struct PushDeviceRegistration: Equatable, Sendable {
    let token: String
    let environment: PushEnvironment
    let bundleId: String
}

struct PushDeepLink: Equatable, Sendable {
    enum Target: Equatable, Sendable {
        case terminal(id: UInt32, made: UInt64)
        case flowPaused(project: String?, worktree: String?)
    }

    let machine: String
    let machineId: UInt64?
    let target: Target

    private nonisolated init(machine: String, machineId: UInt64?, target: Target) {
        self.machine = machine
        self.machineId = machineId
        self.target = target
    }

    nonisolated init?(
        machine: String,
        machineId: UInt64? = nil,
        terminalId: UInt32,
        terminalMade: UInt64
    ) {
        let trimmed = machine.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, terminalId > 0 else { return nil }
        self.machine = trimmed
        self.machineId = machineId
        self.target = .terminal(id: terminalId, made: terminalMade)
    }

    nonisolated static func flowPaused(
        machine: String = "",
        machineId: UInt64? = nil,
        project: String? = nil,
        worktree: String? = nil
    ) -> PushDeepLink {
        PushDeepLink(
            machine: machine.trimmingCharacters(in: .whitespacesAndNewlines),
            machineId: machineId,
            target: .flowPaused(
                project: trimmedNonEmpty(project),
                worktree: trimmedNonEmpty(worktree)))
    }

    nonisolated var terminalId: UInt32? {
        guard case .terminal(let id, _) = target else { return nil }
        return id
    }

    nonisolated var terminalMade: UInt64? {
        guard case .terminal(_, let made) = target else { return nil }
        return made
    }

    nonisolated var project: String? {
        guard case .flowPaused(let project, _) = target else { return nil }
        return project
    }

    nonisolated var worktree: String? {
        guard case .flowPaused(_, let worktree) = target else { return nil }
        return worktree
    }

    nonisolated var visitKey: String {
        guard case .terminal(let id, let made) = target else { return "" }
        return "\(id)-\(made)"
    }

    nonisolated static func parse(userInfo: [AnyHashable: Any]) -> PushDeepLink? {
        guard let lune = userInfo["lune"] as? [AnyHashable: Any] else { return nil }
        let machineId = parseMachineId(lune["machine_id"])
        if trimmedNonEmpty(lune["kind"] as? String) == "flow_paused" {
            return .flowPaused(
                machine: lune["machine"] as? String ?? "",
                machineId: machineId,
                project: lune["project"] as? String,
                worktree: lune["worktree"] as? String)
        }
        guard let rawMachine = lune["machine"] as? String,
            let terminalId = parseUInt32(lune["terminal_id"]), terminalId > 0,
            let terminalMade = parseUInt64(lune["terminal_made"])
        else { return nil }
        return PushDeepLink(
            machine: rawMachine,
            machineId: machineId,
            terminalId: terminalId,
            terminalMade: terminalMade)
    }

    nonisolated static func hexToken(from deviceToken: Data) -> String {
        deviceToken.map { String(format: "%02x", $0) }.joined()
    }

    nonisolated static func pushEnvironment(fromProvisioningData data: Data?) -> PushEnvironment {
        if let data, let env = parseProvisioningApsEnvironment(data) {
            return env
        }
        #if DEBUG
            return .sandbox
        #else
            return .production
        #endif
    }

    func terminalKey(on machineOverride: String? = nil) -> TerminalKey? {
        guard case .terminal(let id, let made) = target else { return nil }
        return terminalKeyFromParts(
            machine: machineOverride ?? machine,
            id: id,
            madeNanos: made)
    }

    private nonisolated static func trimmedNonEmpty(_ value: String?) -> String? {
        guard let trimmed = value?.trimmingCharacters(in: .whitespacesAndNewlines),
            !trimmed.isEmpty
        else {
            return nil
        }
        return trimmed
    }

    private nonisolated static func parseProvisioningApsEnvironment(_ data: Data)
        -> PushEnvironment?
    {
        guard let start = data.range(of: Data("<plist".utf8)),
            let end = data.range(of: Data("</plist>".utf8), in: start.lowerBound..<data.endIndex)
        else {
            return nil
        }
        let plistData = data[start.lowerBound..<end.upperBound]
        guard
            let plist = try? PropertyListSerialization.propertyList(
                from: plistData, options: [], format: nil) as? [String: Any],
            let entitlements = plist["Entitlements"] as? [String: Any],
            let raw = entitlements["aps-environment"] as? String
        else {
            return nil
        }
        switch raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "development": return .sandbox
        case "production": return .production
        default: return nil
        }
    }

    private nonisolated static func parseMachineId(_ value: Any?) -> UInt64? {
        if let text = value as? String {
            let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmed.isEmpty else { return nil }
            if trimmed.count == 16, let hex = UInt64(trimmed, radix: 16), hex != 0 { return hex }
            if let decimal = UInt64(trimmed), decimal != 0 { return decimal }
            return nil
        }
        if let parsed = parseUInt64(value), parsed != 0 { return parsed }
        return nil
    }

    private nonisolated static func parseUInt32(_ value: Any?) -> UInt32? {
        if value is Bool { return nil }
        if let number = value as? UInt32 { return number }
        if let number = value as? Int { return UInt32(exactly: number) }
        if let number = value as? NSNumber {
            guard CFGetTypeID(number) != CFBooleanGetTypeID() else { return nil }
            return UInt32(exactly: number)
        }
        if let text = value as? String {
            return UInt32(text.trimmingCharacters(in: .whitespacesAndNewlines))
        }
        return nil
    }

    private nonisolated static func parseUInt64(_ value: Any?) -> UInt64? {
        if value is Bool { return nil }
        if let text = value as? String {
            return UInt64(text.trimmingCharacters(in: .whitespacesAndNewlines))
        }
        if let number = value as? UInt64 { return number }
        if let number = value as? Int { return UInt64(exactly: number) }
        if let number = value as? NSNumber {
            guard CFGetTypeID(number) != CFBooleanGetTypeID() else { return nil }
            return UInt64(exactly: number)
        }
        return nil
    }
}

@Observable
@MainActor
final class PushRouter {
    var selectedTab: MainTab = .inbox
    var inboxPath: [InboxRoute] = []
    private(set) var pendingDeepLink: PushDeepLink?
    private(set) var routeSequence: UInt64 = 0
    @ObservationIgnored private var resolveTerminal: (PushDeepLink) -> TerminalKey?

    init(resolveTerminal: @escaping (PushDeepLink) -> TerminalKey? = { $0.terminalKey() }) {
        self.resolveTerminal = resolveTerminal
    }

    func setResolver(_ resolver: @escaping (PushDeepLink) -> TerminalKey?) {
        resolveTerminal = resolver
    }

    func route(_ deepLink: PushDeepLink, hasModel: Bool) {
        pendingDeepLink = deepLink
        if hasModel {
            _ = consumePendingIfReady(hasModel: true)
        }
    }

    @discardableResult
    func consumePendingIfReady(hasModel: Bool) -> TerminalKey? {
        guard hasModel, let deepLink = pendingDeepLink else { return nil }
        pendingDeepLink = nil
        switch deepLink.target {
        case .terminal:
            guard let terminal = resolveTerminal(deepLink) else { return nil }
            selectedTab = .inbox
            inboxPath = [.agent(terminal, initialMode: .summary)]
            routeSequence &+= 1
            return terminal
        case .flowPaused:
            selectedTab = .flows
            inboxPath.removeAll()
            routeSequence &+= 1
            return nil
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
    }
}

@MainActor
final class LuneAppDelegate: NSObject, UIApplicationDelegate, UNUserNotificationCenterDelegate {
    private weak var luned: Luned?
    private weak var pushRouter: PushRouter?
    private var pendingToken: String?
    private var pendingDeepLink: PushDeepLink?
    private var hasRequestedAuthorization = false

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

    func requestAuthorizationIfNeeded() {
        guard !hasRequestedAuthorization else { return }
        hasRequestedAuthorization = true
        let center = UNUserNotificationCenter.current()
        Task {
            let granted =
                (try? await center.requestAuthorization(options: [.alert, .sound, .badge]))
                ?? false
            if granted {
                UIApplication.shared.registerForRemoteNotifications()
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
