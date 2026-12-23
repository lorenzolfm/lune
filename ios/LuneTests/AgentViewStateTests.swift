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

        #expect(offlineState.hasAgent)
        #expect(!offlineState.isReached)
        #expect(!offlineState.canInteract)
        #expect(offlineState.showsWaitingContent)
        #expect(offlineState.staleFooter != nil)
        #expect(!offlineState.clearsScreenState(after: onlineState))

        #expect(reachingState.hasAgent)
        #expect(!reachingState.isReached)
        #expect(!reachingState.canInteract)
        #expect(reachingState.showsWaitingContent)
        #expect(reachingState.staleFooter != nil)

        #expect(onlineState.hasAgent)
        #expect(onlineState.isReached)
        #expect(onlineState.canInteract)
        #expect(onlineState.showsWaitingContent)
        #expect(onlineState.staleFooter == nil)
        #expect(!onlineState.clearsScreenState(after: offlineState))

        #expect(unknownMachine.hasAgent)
        #expect(!unknownMachine.isReached)
        #expect(!unknownMachine.canInteract)
        #expect(unknownMachine.staleFooter != nil)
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
        #expect(exited.staleFooter == nil)
    }

    @Test func offlineAvailabilityDisablesReplyActionsWhileOutboxPreservesDraftEdits() {
        let agent = sampleAgent(machine: "vps")
        let lost = machineState(reached: .unreached(why: Explained("offline"), since: nil))
        let offline = AgentAvailability(agent: agent, machine: lost)
        let answering = false

        #expect(offline.showsWaitingContent)
        #expect(!offline.canInteract)
        #expect(!(offline.canInteract && !answering))

        let outbox = Outbox()
        #expect(!outbox.locked)
        #expect(!outbox.ready)

        outbox.typed = "draft reply"
        #expect(outbox.typed == "draft reply")
        #expect(outbox.ready)

        outbox.typed = "edited offline reply"
        #expect(outbox.typed == "edited offline reply")
        #expect(!outbox.locked)
        #expect(outbox.ready)
    }

    @Test func voiceDictationClearsNoticeWhileOffline() async {
        let agent = sampleAgent(machine: "vps")
        let lost = machineState(reached: .unreached(why: Explained("offline"), since: nil))
        let offline = AgentAvailability(agent: agent, machine: lost)
        let expectedNotice = DictationNotice(
            message: "Speech recognition is turned off. Enable it in Settings or type your reply.",
            opensSettings: true
        )
        let dictation = VoiceDictation(
            requestSpeech: { expectedNotice },
            requestMicrophone: { false }
        )
        let outbox = Outbox()

        #expect(offline.showsWaitingContent)
        #expect(!offline.canInteract)

        dictation.toggle(into: outbox)
        for _ in 0..<200 {
            if dictation.notice != nil {
                break
            }
            try? await Task.sleep(for: .milliseconds(5))
        }

        #expect(!dictation.isActive)
        #expect(dictation.notice == expectedNotice)

        dictation.clearNotice()
        #expect(dictation.notice == nil)
    }
}
