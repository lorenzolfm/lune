import Foundation
import LunePhone
import Testing

@testable import Lune

nonisolated private func machineState(
    name: String = "vps",
    route: At? = nil,
    reached: Reached
) -> Machine {
    Machine(
        name: name,
        at: route ?? At(via: name, on: nil),
        reached: reached,
        mainOrchestrator: nil,
        held: .untold,
        tally: Tally(waiting: 0, dots: 0, busy: 0))
}

@MainActor
struct AgentViewStateTests {
    @Test func screenReadingReloadsWhenRouteReturnsOrChanges() {
        let agent = sampleAgent(machine: "vps")
        let direct = At(via: "vps", on: nil)
        let bridged = At(via: "mac", on: "vps")

        let offline = AgentAvailability(
            agent: agent,
            machine: machineState(
                route: direct, reached: .unreached(why: Explained("offline"), since: nil))
        ).screenReading(active: true)
        let reconnected = AgentAvailability(
            agent: agent,
            machine: machineState(route: direct, reached: .reached)
        ).screenReading(active: true)
        let failedOver = AgentAvailability(
            agent: agent,
            machine: machineState(route: bridged, reached: .reached)
        ).screenReading(active: true)
        let inactive = AgentAvailability(
            agent: agent,
            machine: machineState(route: direct, reached: .reached)
        ).screenReading(active: false)
        let exited = AgentAvailability(
            agent: nil,
            machine: machineState(route: direct, reached: .reached)
        ).screenReading(active: true)

        #expect(!offline.shouldLoad)
        #expect(reconnected.shouldLoad)
        #expect(failedOver.shouldLoad)
        #expect(!inactive.shouldLoad)
        #expect(!exited.shouldLoad)
        #expect(offline == .idle)
        #expect(inactive == .idle)
        #expect(exited == .idle)
        #expect(offline != reconnected)
        #expect(reconnected != failedOver)
        #expect(reconnected != exited)
    }

    @Test func availabilityDisablesControlsWhileOfflineOrReachingAndPreservesCachedContent() {
        let agent = sampleAgent(machine: "vps")
        let lost = machineState(reached: .unreached(why: Explained("offline"), since: nil))
        let reaching = machineState(reached: .reaching)
        let reached = machineState(reached: .reached)

        let offlineState = AgentAvailability(agent: agent, machine: lost)
        let reachingState = AgentAvailability(agent: agent, machine: reaching)
        let onlineState = AgentAvailability(agent: agent, machine: reached)
        let unknownMachine = AgentAvailability(agent: agent, machine: nil)

        let withScreenFooter =
            "Agent status and screen may be out of date until this machine reconnects."
        let statusOnlyFooter = "Agent status may be out of date until this machine reconnects."

        #expect(offlineState.hasAgent)
        #expect(!offlineState.isReached)
        #expect(!offlineState.canInteract)
        #expect(offlineState.showsWaitingContent)
        #expect(offlineState.staleFooter(hasScreen: true) == withScreenFooter)
        #expect(offlineState.staleFooter(hasScreen: false) == statusOnlyFooter)
        #expect(!offlineState.clearsScreenState(after: onlineState))

        #expect(reachingState.hasAgent)
        #expect(!reachingState.isReached)
        #expect(!reachingState.canInteract)
        #expect(reachingState.showsWaitingContent)
        #expect(reachingState.staleFooter(hasScreen: true) == withScreenFooter)
        #expect(reachingState.staleFooter(hasScreen: false) == statusOnlyFooter)
        #expect(reachingState != offlineState)
        #expect(!reachingState.clearsScreenState(after: offlineState))
        #expect(!offlineState.clearsScreenState(after: reachingState))

        #expect(onlineState.hasAgent)
        #expect(onlineState.isReached)
        #expect(onlineState.canInteract)
        #expect(onlineState.showsWaitingContent)
        #expect(onlineState.staleFooter(hasScreen: true) == nil)
        #expect(onlineState.staleFooter(hasScreen: false) == nil)
        #expect(!onlineState.clearsScreenState(after: offlineState))

        #expect(unknownMachine.hasAgent)
        #expect(!unknownMachine.isReached)
        #expect(!unknownMachine.canInteract)
        #expect(unknownMachine.staleFooter(hasScreen: true) == withScreenFooter)
        #expect(unknownMachine.staleFooter(hasScreen: false) == statusOnlyFooter)
    }

    @Test func screenPlaceholderMatchesAvailabilityAndLoadedState() {
        let agent = sampleAgent(machine: "vps")
        let offline = AgentAvailability(
            agent: agent,
            machine: machineState(reached: .unreached(why: Explained("offline"), since: nil)))
        let reaching = AgentAvailability(
            agent: agent, machine: machineState(reached: .reaching))
        let reached = AgentAvailability(
            agent: agent, machine: machineState(reached: .reached))
        let unknownMachine = AgentAvailability(agent: agent, machine: nil)
        let exited = AgentAvailability(agent: nil, machine: machineState(reached: .reached))

        let empty = AgentScreen<String>.empty
        #expect(empty.placeholder(for: reached) == .loading)
        #expect(empty.placeholder(for: reaching) == .reaching(machine: "vps"))
        #expect(empty.placeholder(for: offline) == .offline)
        #expect(empty.placeholder(for: unknownMachine) == .offline)
        #expect(empty.placeholder(for: exited) == nil)

        let loaded = AgentScreen.loaded("cached screen")
        #expect(loaded.placeholder(for: reached) == nil)
        #expect(loaded.placeholder(for: reaching) == nil)
        #expect(loaded.placeholder(for: offline) == nil)
        #expect(loaded.placeholder(for: exited) == nil)

        let failedEmpty = AgentScreen<String>.failed("timed out", cached: nil)
        #expect(failedEmpty.visibleError(for: reached) == "timed out")
        #expect(failedEmpty.placeholder(for: reached) == nil)
        #expect(failedEmpty.visibleError(for: offline) == nil)
        #expect(failedEmpty.placeholder(for: offline) == .offline)
        #expect(failedEmpty.visibleError(for: reaching) == nil)
        #expect(failedEmpty.placeholder(for: reaching) == .reaching(machine: "vps"))
        #expect(failedEmpty.visibleError(for: exited) == nil)
        #expect(failedEmpty.placeholder(for: exited) == nil)
    }

    @Test func screenStateDropsReadErrorsOnDisconnectAndReloadWhilePreservingCachedScreen() {
        let agent = sampleAgent(machine: "vps")
        let offline = AgentAvailability(
            agent: agent,
            machine: machineState(reached: .unreached(why: Explained("offline"), since: nil)))
        let reaching = AgentAvailability(
            agent: agent, machine: machineState(reached: .reaching))
        let reached = AgentAvailability(
            agent: agent, machine: machineState(reached: .reached))

        var emptyScreen = AgentScreen<String>.empty
        let showsOfflineError = emptyScreen.failLoad("connection lost", availability: offline)
        #expect(!showsOfflineError)
        #expect(emptyScreen == .empty)
        let showsReachingError = emptyScreen.failLoad("connection lost", availability: reaching)
        #expect(!showsReachingError)
        #expect(emptyScreen == .empty)
        let showsReachedError = emptyScreen.failLoad("pane unreadable", availability: reached)
        #expect(showsReachedError)
        #expect(emptyScreen == .failed("pane unreadable", cached: nil))
        #expect(emptyScreen.disconnected == .empty)
        emptyScreen.beginLoad()
        #expect(emptyScreen == .empty)

        var cachedScreen = AgentScreen.loaded("cached screen")
        let showsRefreshError = cachedScreen.failLoad("refresh failed", availability: reached)
        #expect(showsRefreshError)
        #expect(cachedScreen == .failed("refresh failed", cached: "cached screen"))
        #expect(cachedScreen.hasContent)
        #expect(cachedScreen.visibleError(for: reached) == "refresh failed")
        #expect(cachedScreen.visibleError(for: offline) == nil)
        #expect(cachedScreen.disconnected == .loaded("cached screen"))
        let showsCachedOfflineError = cachedScreen.failLoad(
            "offline error", availability: offline)
        #expect(!showsCachedOfflineError)
        #expect(cachedScreen == .loaded("cached screen"))

        cachedScreen.finishLoad("fresh screen")
        #expect(cachedScreen == .loaded("fresh screen"))
    }

    @Test func availabilityClearsStateWhenAgentExitsOrChangesIdentity() {
        let first = sampleAgent(machine: "vps", pid: 42)
        let second = sampleAgent(machine: "vps", pid: 99)
        let reached = machineState(reached: .reached)

        let present = AgentAvailability(agent: first, machine: reached)
        let replacement = AgentAvailability(agent: second, machine: reached)
        let exited = AgentAvailability(agent: nil, machine: reached)

        #expect(exited.clearsScreenState(after: present))
        #expect(replacement.clearsScreenState(after: present))
        #expect(!present.clearsScreenState(after: present))
        #expect(!exited.clearsScreenState(after: exited))
        #expect(!present.clearsScreenState(after: exited))
        #expect(!exited.hasAgent)
        #expect(!exited.canInteract)
        #expect(!exited.showsWaitingContent)
        #expect(exited.staleFooter(hasScreen: true) == nil)
        #expect(exited.staleFooter(hasScreen: false) == nil)
    }

    @Test func composerAccessDraftsOfflineAndLocksWhenBusyOrExited() {
        let agent = sampleAgent(machine: "vps")
        let lost = machineState(reached: .unreached(why: Explained("offline"), since: nil))
        let reaching = machineState(reached: .reaching)
        let reached = machineState(reached: .reached)

        let offlineState = AgentAvailability(agent: agent, machine: lost)
        let reachingState = AgentAvailability(agent: agent, machine: reaching)
        let unknownMachine = AgentAvailability(agent: agent, machine: nil)
        let onlineState = AgentAvailability(agent: agent, machine: reached)
        let exitedState = AgentAvailability(agent: nil, machine: reached)

        for unreached in [offlineState, reachingState, unknownMachine] {
            let idle = unreached.composerAccess(busy: false)
            #expect(idle == .draftOnly)
            #expect(!idle.canSend)
            #expect(idle.canDictate)
            #expect(unreached.composerAccess(busy: true) == .locked)
        }

        let onlineIdle = onlineState.composerAccess(busy: false)
        #expect(onlineIdle == .full)
        #expect(onlineIdle.canSend)
        #expect(onlineIdle.canDictate)
        #expect(onlineState.composerAccess(busy: true) == .locked)

        #expect(exitedState.composerAccess(busy: false) == .locked)
        #expect(exitedState.composerAccess(busy: true) == .locked)
    }
}
