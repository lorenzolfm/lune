import Foundation
import LunePhone

struct LunedPushState {
    var registration: PushDeviceRegistration?
    var registered: [String: PushDeviceRegistration] = [:]

    mutating func clear(host: String) {
        registered[host] = nil
    }

    mutating func clearAll() {
        registered.removeAll()
    }
}

extension Luned {
    func setPushToken(
        _ token: String,
        environment: PushEnvironment,
        bundleId: String = Bundle.main.bundleIdentifier ?? "com.lorenzolfm.lune"
    ) {
        let trimmed = token.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        let next = PushDeviceRegistration(
            token: trimmed, environment: environment, bundleId: bundleId)
        if push.registration != next {
            push.clearAll()
        }
        push.registration = next
        for reach in reaches {
            registerPushIfNeeded(for: reach)
        }
    }

    func registerPushIfNeeded(reachId: UInt64) {
        if let updated = reaches.first(where: { $0.id == reachId }) {
            registerPushIfNeeded(for: updated)
        }
    }

    func registerPushIfNeeded(for reach: Reach) {
        guard let registration = push.registration, reach.reached.isReached,
            push.registered[reach.host] != registration,
            case .watching(let core, _) = reach.wire
        else { return }
        let host = reach.host
        push.registered[host] = registration
        Task { [weak self] in
            do {
                try await core.registerPushDevice(
                    token: registration.token,
                    environment: registration.environment,
                    bundleId: registration.bundleId)
            } catch {
                guard let self else { return }
                if self.push.registered[host] == registration {
                    self.push.registered[host] = nil
                }
            }
        }
    }

    func stopAndUnregisterPush(_ reach: Reach) {
        if case .watching(let core, _) = reach.wire {
            if let token = push.registration?.token {
                Task { _ = try? await core.unregisterPushDevice(token: token) }
            }
            core.stop()
        }
        push.clear(host: reach.host)
    }

    func resolveTerminal(for deepLink: PushDeepLink.Terminal) -> TerminalKey? {
        if let machineId = deepLink.machineId,
            let host = reaches.first(where: { ids[$0.host] == machineId })?.host
        {
            return deepLink.terminalKey(on: host)
        }
        if let machines = model?.machines {
            if machines.contains(where: { $0.name == deepLink.machine }) {
                return deepLink.terminalKey()
            }
            let targetShort = Self.shortHost(deepLink.machine)
            if let matched = machines.first(where: {
                Self.shortHost($0.name).caseInsensitiveCompare(targetShort) == .orderedSame
            }) {
                return deepLink.terminalKey(on: matched.name)
            }
        }
        if let inbox = model?.inbox {
            let matches = inbox.compactMap(\.seatedTerminal).filter {
                $0.visitKey() == deepLink.visitKey
            }
            if matches.count == 1 {
                return matches[0]
            }
        }
        return deepLink.terminalKey()
    }

    private static func shortHost(_ host: String) -> String {
        let trimmed = host.trimmingCharacters(in: .whitespacesAndNewlines)
        if let dot = trimmed.firstIndex(of: ".") {
            return String(trimmed[..<dot])
        }
        return trimmed
    }
}
