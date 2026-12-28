import Accessibility
import Foundation
import LunePhone
import Observation
import SwiftUI
import Testing
import UIKit

@testable import Lune

nonisolated private func targetMachineState(
    name: String = "vps",
    reached: Reached
) -> Machine {
    Machine(
        name: name,
        at: At(via: name, on: nil),
        reached: reached,
        mainOrchestrator: nil,
        held: .untold,
        tally: Tally(waiting: 0, dots: 0, busy: 0))
}

@MainActor
struct NewAgentStateTests {
    @Test func reachTellsReachingFromOfflineAndCountsAMissingMachineAsOffline() {
        func reach(_ reached: Reached) -> NewAgentReach {
            NewAgentReach(MachineReach(targetMachineState(reached: reached)))
        }
        #expect(reach(.reached) == .reached)
        #expect(reach(.reaching) == .reaching)
        #expect(reach(.unreached(why: Explained("offline"), since: nil)) == .offline)
        #expect(NewAgentReach(nil) == .offline)
    }

    @Test func launchStateBlocksStartAndRetryButAllowsDictationWhileReachingOrOffline() {
        let hints: [(NewAgentReach, String)] = [
            (.reaching, "Reaching vps…"),
            (.offline, "vps is offline. Reconnect to start."),
        ]

        for (reach, hint) in hints {
            let state = NewAgentLaunchState(
                machine: "vps",
                reach: reach,
                branch: "fix-bug",
                prompt: "Investigate the crash",
                isLocked: false,
                isLanded: false
            )

            #expect(state.composerAccess == .draftOnly)
            #expect(!state.ready)
            #expect(!state.canStart)
            #expect(state.canDictate)
            #expect(state.bottomBarHint == hint)
        }
    }

    @Test func launchStateShowsMissingFieldHintsWhenOnlineAndAllowsLaunchWhenReady() {
        func online(branch: String, prompt: String) -> NewAgentLaunchState {
            NewAgentLaunchState(
                machine: "vps",
                reach: .reached,
                branch: branch,
                prompt: prompt,
                isLocked: false,
                isLanded: false
            )
        }

        let empty = online(branch: "   ", prompt: "\n")
        #expect(empty.composerAccess == .full)
        #expect(!empty.ready)
        #expect(!empty.canStart)
        #expect(empty.canDictate)
        #expect(empty.bottomBarHint == "Enter a branch name and prompt to start.")

        let promptOnly = online(branch: "", prompt: "Run tests")
        #expect(promptOnly.composerAccess == .full)
        #expect(!promptOnly.ready)
        #expect(!promptOnly.canStart)
        #expect(promptOnly.canDictate)
        #expect(promptOnly.bottomBarHint == "Enter a branch name to start.")

        let branchOnly = online(branch: "fix-bug", prompt: "")
        #expect(branchOnly.composerAccess == .full)
        #expect(branchOnly.ready)
        #expect(!branchOnly.canStart)
        #expect(branchOnly.canDictate)
        #expect(branchOnly.bottomBarHint == "Enter or dictate a prompt to start.")

        let ready = online(branch: "fix-bug", prompt: "Run tests")
        #expect(ready.composerAccess == .full)
        #expect(ready.ready)
        #expect(ready.canStart)
        #expect(ready.canDictate)
        #expect(ready.bottomBarHint == nil)
    }

    @Test func launchStateGatesDictationAndHidesHintsWhileLockedOrLanded() {
        for reach in [NewAgentReach.reached, .reaching, .offline] {
            for (isLocked, isLanded) in [(true, false), (false, true)] {
                let state = NewAgentLaunchState(
                    machine: "vps",
                    reach: reach,
                    branch: "fix-bug",
                    prompt: "Run tests",
                    isLocked: isLocked,
                    isLanded: isLanded
                )
                #expect(state.composerAccess == .locked)
                #expect(!state.ready)
                #expect(!state.canStart)
                #expect(!state.canDictate)
                #expect(state.bottomBarHint == nil)
            }
        }
    }

    @Test func handoffStatusDistinguishesWaitingReachingAndOffline() {
        let waiting = NewAgentHandoffStatus(
            destination: nil,
            machine: "vps",
            reach: .reached
        )
        #expect(waiting == .waiting)
        #expect(waiting.destination == nil)
        #expect(waiting.showsProgress)
        #expect(waiting.statusMessage == "Waiting for the terminal to appear…")

        let offline = NewAgentHandoffStatus(
            destination: nil,
            machine: "vps",
            reach: .offline
        )
        #expect(offline == .offline(machine: "vps"))
        #expect(offline.destination == nil)
        #expect(!offline.showsProgress)
        #expect(
            offline.statusMessage == "vps is offline. Refresh to try reaching it again.")

        let reaching = NewAgentHandoffStatus(
            destination: nil,
            machine: "vps",
            reach: .reaching
        )
        #expect(reaching == .reaching(machine: "vps"))
        #expect(reaching.destination == nil)
        #expect(reaching.showsProgress)
        #expect(reaching.statusMessage == "Reaching vps…")
    }

    @Test func handoffStatusIsReadyWithItsDestinationAlsoWhileOffline() {
        let key = FakeTerminalKey(machine: "vps", visitKey: "1-100")
        let readyAgent = NewAgentHandoffStatus(
            destination: .agent(key),
            machine: "vps",
            reach: .reached
        )
        if case .agent(let terminal) = readyAgent.destination {
            #expect(terminal === key)
        } else {
            Issue.record("expected the agent, not \(readyAgent)")
        }
        #expect(!readyAgent.showsProgress)
        #expect(readyAgent.statusMessage == nil)

        let readyWhileOffline = NewAgentHandoffStatus(
            destination: .terminal(TerminalPlace(terminal: key, title: "shell")),
            machine: "vps",
            reach: .offline
        )
        if case .terminal(let place) = readyWhileOffline.destination {
            #expect(place.terminal === key)
            #expect(place.title == "shell")
        } else {
            Issue.record("expected the terminal, not \(readyWhileOffline)")
        }
        #expect(!readyWhileOffline.showsProgress)
        #expect(readyWhileOffline.statusMessage == nil)
    }

    @Test func handoffStatusSpeaksWaitingRefreshAndReadyWithoutDuplicatingReachability() {
        let key = FakeTerminalKey(machine: "vps", visitKey: "1-200")
        let agent = NewAgentHandoffStatus.ready(.agent(key))
        let terminal = NewAgentHandoffStatus.ready(
            .terminal(TerminalPlace(terminal: key, title: "shell")))
        let waiting = NewAgentHandoffStatus.waiting
        let reaching = NewAgentHandoffStatus.reaching(machine: "vps")
        let offline = NewAgentHandoffStatus.offline(machine: "vps")
        let refreshing = SettledSpoken(
            Spoken("Refreshing…", .low), settles: AnnouncementBus.busySettle)

        #expect(
            waiting.settledSpoken(isRefreshing: false)
                == SettledSpoken(
                    Spoken("Waiting for the terminal to appear…", .low),
                    settles: AnnouncementBus.busySettle))
        #expect(waiting.settledSpoken(isRefreshing: true) == refreshing)
        #expect(reaching.settledSpoken(isRefreshing: false) == nil)
        #expect(reaching.settledSpoken(isRefreshing: true) == refreshing)
        #expect(offline.settledSpoken(isRefreshing: false) == nil)
        #expect(offline.settledSpoken(isRefreshing: true) == refreshing)
        #expect(agent.settledSpoken(isRefreshing: false) == SettledSpoken(Spoken("Agent ready")))
        #expect(agent.settledSpoken(isRefreshing: true) == SettledSpoken(Spoken("Agent ready")))
        #expect(
            terminal.settledSpoken(isRefreshing: false) == SettledSpoken(Spoken("Terminal ready")))
    }
}

@MainActor
struct NewAgentLaunchOptionAndObservationTests {
    @Test func changingTheHarnessClearsTheModelAndOnlyAnEffortItDoesNotSupport() {
        var choices = NewAgentLaunchChoices()
        #expect(choices.effortLevels == effortLevels(harness: .claudeCode))

        choices.harness = .codex
        #expect(choices.effortLevels == effortLevels(harness: .codex))
        choices.model = "some-model"
        choices.effort = "ultra"

        choices.harness = .codex
        #expect(choices.model == "some-model")
        #expect(choices.effort == "ultra")

        choices.harness = .claudeCode
        #expect(choices.effortLevels == effortLevels(harness: .claudeCode))
        #expect(choices.model.isEmpty)
        #expect(choices.effort.isEmpty)

        choices.effort = "high"
        choices.harness = .pi
        #expect(choices.effort == "high")
    }

    @Test func thePermissionNoticeFollowsTheHarnessAndTheMode() throws {
        let supervisedPi = try #require(permissionNotice(harness: .pi, mode: .supervised))
        let supervisedAgy = try #require(permissionNotice(harness: .antigravity, mode: .supervised))
        #expect(supervisedPi != supervisedAgy)

        var choices = NewAgentLaunchChoices()
        #expect(choices.permissionNotice == nil)

        choices.permissionMode = .supervised
        #expect(choices.permissionNotice == nil)
        choices.harness = .pi
        #expect(choices.permissionNotice == supervisedPi)
        choices.harness = .antigravity
        #expect(choices.permissionNotice == supervisedAgy)
        choices.permissionMode = .fullAccess
        #expect(choices.permissionNotice == nil)
        choices.permissionMode = .supervised
        #expect(choices.permissionNotice == supervisedAgy)
        choices.permissionMode = nil
        #expect(choices.permissionNotice == nil)
    }

    @Test func machineReachesDoesNotWakeOnUnrelatedModelUpdates() async throws {
        let suiteName = "lune-tests-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let terminal = FakeTerminalKey(machine: "vps", visitKey: "4-999")
        let reachState = LockedBox<Reached>(.reached)
        let luned = Luned(
            defaults: defaults,
            visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
            gatherWindow: .milliseconds(20),
            initialVisits: FakeVisits(),
            gatherCompute: { input in
                let seen = !input.visits.listed().isEmpty
                let agent = sampleAgent(
                    machine: "vps",
                    sessionCostMicroUsd: seen ? 500 : 100,
                    terminal: terminal,
                    status: .waiting(why: .permission, message: "Run?"),
                    mark: seen ? .idle : .finished,
                    since: Date(timeIntervalSince1970: 100))
                let reached = reachState.withLock { $0 }
                return Model(
                    machines: [targetMachineState(name: "vps", reached: reached)],
                    inbox: [agent],
                    flows: [],
                    needs: [],
                    subscriptions: [])
            })

        try luned.add("vps")
        await luned.waitForGather()

        let wakes = LockedBox<Int>(0)
        withObservationTracking {
            #expect(luned.machineReaches.first { $0.name == "vps" }?.isReached == true)
        } onChange: {
            wakes.withLock { $0 += 1 }
        }

        luned.saw(terminal)
        await luned.waitForGather()
        #expect(luned.agent(at: terminal)?.mark == .idle)
        #expect(wakes.withLock { $0 } == 0)

        reachState.withLock { $0 = .unreached(why: Explained("offline"), since: nil) }
        luned.saw(FakeTerminalKey(machine: "vps", visitKey: "4-1000"))
        await luned.waitForGather()
        #expect(wakes.withLock { $0 } == 1)
        #expect(luned.machineReaches.first { $0.name == "vps" }?.isReached == false)
    }
}

@MainActor
struct NewAgentAccessibilityTests {
    @Test func permissionNoticeUsesPaletteMuteWithAccessibleContrastOnSurface() throws {
        #expect(NewAgentPermissionNotice.foregroundColor == Palette.mute)

        let appearances: [(UIUserInterfaceStyle, UIAccessibilityContrast)] = [
            (.light, .normal),
            (.light, .high),
            (.dark, .normal),
            (.dark, .high),
        ]
        for (style, contrast) in appearances {
            let traits = UITraitCollection { mutableTraits in
                mutableTraits.userInterfaceStyle = style
                mutableTraits.accessibilityContrast = contrast
            }
            let ratio = try contrastRatio(
                foreground: NewAgentPermissionNotice.foregroundColor,
                background: Palette.surface,
                traits: traits)
            #expect(ratio >= 4.5)
        }

        let notice = try #require(permissionNotice(harness: .pi, mode: .supervised))
        let host = UIHostingController(rootView: NewAgentPermissionNotice(notice: notice))
        let size = host.sizeThatFits(
            in: CGSize(width: 320, height: CGFloat.greatestFiniteMagnitude))
        #expect(size.width > 0)
        #expect(size.height > 0)
    }

    @Test func startingButtonLabelHidesDecorativeProgressViewFromVoiceOver() async throws {
        let scene = try #require(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(
            rootView: NewAgentStartButtonLabel(isLocked: true))
        window.isHidden = false
        defer { window.isHidden = true }

        for _ in 0..<100 where accessibilityNodes(in: window).isEmpty {
            try await Task.sleep(for: .milliseconds(10))
        }

        let nodes = accessibilityNodes(in: window)
        #expect(nodes.count == 1)
        #expect(nodes.compactMap(\.accessibilityLabel) == ["Starting…"])
    }

    private func contrastRatio(
        foreground: Color,
        background: Color,
        traits: UITraitCollection
    ) throws -> Double {
        let fgLuminance = try relativeLuminance(UIColor(foreground).resolvedColor(with: traits))
        let bgLuminance = try relativeLuminance(UIColor(background).resolvedColor(with: traits))
        let lighter = max(fgLuminance, bgLuminance)
        let darker = min(fgLuminance, bgLuminance)
        return (lighter + 0.05) / (darker + 0.05)
    }

    private func relativeLuminance(_ color: UIColor) throws -> Double {
        var red: CGFloat = 0
        var green: CGFloat = 0
        var blue: CGFloat = 0
        var alpha: CGFloat = 0
        try #require(color.getRed(&red, green: &green, blue: &blue, alpha: &alpha))
        let channel: (CGFloat) -> Double = { value in
            let scalar = Double(value)
            return scalar <= 0.04045 ? scalar / 12.92 : pow((scalar + 0.055) / 1.055, 2.4)
        }
        return 0.2126 * channel(red) + 0.7152 * channel(green) + 0.0722 * channel(blue)
    }

    private func accessibilityNodes(in root: Any) -> [NSObject] {
        guard let object = root as? NSObject else { return [] }
        var nodes = object.isAccessibilityElement ? [object] : []
        if let children = object.accessibilityElements, !children.isEmpty {
            nodes.append(contentsOf: children.flatMap(accessibilityNodes))
        } else if let view = object as? UIView {
            nodes.append(contentsOf: view.subviews.flatMap(accessibilityNodes))
        }
        return nodes
    }
}
