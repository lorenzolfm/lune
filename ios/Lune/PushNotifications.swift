import CoreFoundation
import Foundation
import LunePhone

enum MainTab: Hashable {
    case inbox, work, flows, usage
}

struct PushDeviceRegistration: Equatable, Sendable {
    let token: String
    let environment: PushEnvironment
    let bundleId: String
}

enum PushDeepLink: Equatable, Sendable {
    private enum PayloadKind: String {
        case agentWaiting = "agent_waiting"
        case flowPaused = "flow_paused"
    }

    struct Terminal: Equatable, Sendable {
        let machine: String
        let machineId: UInt64?
        let terminalId: UInt32
        let terminalMade: UInt64

        nonisolated init?(
            machine: String,
            machineId: UInt64? = nil,
            terminalId: UInt32,
            terminalMade: UInt64
        ) {
            let trimmed = machine.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmed.isEmpty, terminalId > 0, machineId != 0 else { return nil }
            self.machine = trimmed
            self.machineId = machineId
            self.terminalId = terminalId
            self.terminalMade = terminalMade
        }

        nonisolated var visitKey: String {
            "\(terminalId)-\(terminalMade)"
        }

        func terminalKey(on machineOverride: String? = nil) -> TerminalKey? {
            terminalKeyFromParts(
                machine: machineOverride ?? machine,
                id: terminalId,
                madeNanos: terminalMade)
        }
    }

    struct FlowPaused: Equatable, Sendable {
        let machine: String?
        let machineId: UInt64?
        let project: String?
        let worktree: String?

        nonisolated init?(
            machine: String? = nil,
            machineId: UInt64? = nil,
            project: String? = nil,
            worktree: String? = nil
        ) {
            guard machineId != 0 else { return nil }
            self.machine = PushDeepLink.trimmedNonEmpty(machine)
            self.machineId = machineId
            self.project = PushDeepLink.trimmedNonEmpty(project)
            self.worktree = PushDeepLink.trimmedNonEmpty(worktree)
        }
    }

    case terminal(Terminal)
    case flowPaused(FlowPaused)

    nonisolated static func terminal(
        machine: String,
        machineId: UInt64? = nil,
        terminalId: UInt32,
        terminalMade: UInt64
    ) -> PushDeepLink? {
        Terminal(
            machine: machine,
            machineId: machineId,
            terminalId: terminalId,
            terminalMade: terminalMade
        ).map(PushDeepLink.terminal)
    }

    nonisolated static func flowPaused(
        machine: String? = nil,
        machineId: UInt64? = nil,
        project: String? = nil,
        worktree: String? = nil
    ) -> PushDeepLink? {
        FlowPaused(
            machine: machine,
            machineId: machineId,
            project: project,
            worktree: worktree
        ).map(PushDeepLink.flowPaused)
    }

    nonisolated static func parse(userInfo: [AnyHashable: Any]) -> PushDeepLink? {
        guard let lune = userInfo["lune"] as? [AnyHashable: Any] else { return nil }
        let kind: PayloadKind
        if let rawKind = lune["kind"] {
            guard let text = trimmedNonEmpty(rawKind as? String),
                let parsed = PayloadKind(rawValue: text)
            else { return nil }
            kind = parsed
        } else {
            kind = .agentWaiting
        }
        let machineId = parseMachineId(lune["machine_id"])
        switch kind {
        case .flowPaused:
            return .flowPaused(
                machine: lune["machine"] as? String,
                machineId: machineId,
                project: lune["project"] as? String,
                worktree: lune["worktree"] as? String)
        case .agentWaiting:
            guard let rawMachine = lune["machine"] as? String,
                let terminalId = parseUInt32(lune["terminal_id"]), terminalId > 0,
                let terminalMade = parseUInt64(lune["terminal_made"])
            else { return nil }
            return .terminal(
                machine: rawMachine,
                machineId: machineId,
                terminalId: terminalId,
                terminalMade: terminalMade)
        }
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
