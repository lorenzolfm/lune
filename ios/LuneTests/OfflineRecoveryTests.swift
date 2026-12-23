import Foundation
import LunePhone
import Testing

@testable import Lune

private struct OfflineSendError: Error {}

@MainActor
struct OfflineRecoveryTests {
    private var offline: Reached {
        .unreached(why: Explained("offline"), since: nil)
    }

    private var offlineAway: AwayReach {
        .unreached(why: Explained("offline"), since: nil)
    }

    private func reach(_ name: String, via: String? = nil, reached: Reached = .reached)
        -> MachineReach
    {
        MachineReach(name: name, via: via ?? name, reached: reached)
    }

    @Test func talkPollKeyIsInactiveWhenHostIsUnreachedReachingOrMissing() {
        let unreached = reach("mac", reached: offline)
        let reaching = reach("mac", reached: .reaching)
        let reached = reach("mac", reached: .reached)

        #expect(
            TalkPollKey.resolve(
                isTalk: true, sceneActive: true, reach: unreached, epoch: 1, retryCount: 0
            ) == .inactive
        )
        #expect(
            TalkPollKey.resolve(
                isTalk: true, sceneActive: true, reach: reaching, epoch: 1, retryCount: 0
            ) == .inactive
        )
        #expect(
            TalkPollKey.resolve(
                isTalk: true, sceneActive: true, reach: nil, epoch: 1, retryCount: 0
            ) == .inactive
        )
        #expect(
            TalkPollKey.resolve(
                isTalk: false, sceneActive: true, reach: reached, epoch: 1, retryCount: 0
            ) == .inactive
        )
        #expect(
            TalkPollKey.resolve(
                isTalk: true, sceneActive: false, reach: reached, epoch: 1, retryCount: 0
            ) == .inactive
        )
    }

    @Test func talkPollKeyResumesActiveWhenHostReconnects() {
        let before = TalkPollKey.resolve(
            isTalk: true,
            sceneActive: true,
            reach: reach("mac", reached: offline),
            epoch: 2,
            retryCount: 1
        )
        #expect(before == .inactive)

        let after = TalkPollKey.resolve(
            isTalk: true,
            sceneActive: true,
            reach: reach("mac", reached: .reached),
            epoch: 2,
            retryCount: 1
        )
        #expect(after == .active(machine: "mac", epoch: 2, retryCount: 1))
        #expect(after != before)
    }

    @Test func chatHistoryCarriesDraftOnOfflineSwitchWithoutLeavingRecentStub() throws {
        var chats = ChatHistory()
        chats.pick("mac", .claudeCode)
        let source = try #require(chats.current)
        source.outbox.typed = "ship the fix"

        chats.pick("linux", .claudeCode, carryDraft: true)

        let target = try #require(chats.current)
        #expect(target.machine == "linux")
        #expect(target.harness == .claudeCode)
        #expect(target.outbox.typed == "ship the fix")
        #expect(source.outbox.typed.isEmpty)
        #expect(chats.recent.isEmpty)
    }

    @Test func chatHistoryDoesNotClobberExistingTargetDraftOnOfflineSwitch() throws {
        var chats = ChatHistory()
        chats.pick("linux", .claudeCode)
        let existingTarget = try #require(chats.current)
        existingTarget.outbox.typed = "existing linux draft"

        chats.pick("mac", .claudeCode)
        let offlineSource = try #require(chats.current)
        offlineSource.outbox.typed = "offline mac draft"

        chats.pick("linux", .claudeCode, carryDraft: true)

        let active = try #require(chats.current)
        #expect(active === existingTarget)
        #expect(active.outbox.typed == "existing linux draft")
        #expect(offlineSource.outbox.typed == "offline mac draft")
        #expect(chats.recent.contains { $0 === offlineSource })
    }

    @Test func chatHistoryRegularPickDoesNotTransferDraft() throws {
        var chats = ChatHistory()
        chats.pick("mac", .claudeCode)
        let source = try #require(chats.current)
        source.outbox.typed = "stay on mac"

        chats.pick("linux", .claudeCode)

        let target = try #require(chats.current)
        #expect(target.machine == "linux")
        #expect(target.outbox.typed.isEmpty)
        #expect(source.outbox.typed == "stay on mac")
        #expect(chats.recent.contains { $0 === source })
    }

    @Test func chatHistoryLeavesNoFailureBehindWithACarriedDraft() async throws {
        var chats = ChatHistory()
        chats.pick("mac", .claudeCode)
        let source = try #require(chats.current)
        source.outbox.typed = "ship the fix"
        await source.outbox.send { _ in throw OfflineSendError() }
        guard case .failed = source.outbox.outgoing else {
            Issue.record("a send that throws must fail")
            return
        }

        chats.pick("linux", .claudeCode, carryDraft: true)

        #expect(chats.current?.outbox.typed == "ship the fix")
        #expect(source.outbox.typed.isEmpty)
        #expect(source.outbox.outgoing == .typing)
    }

    @Test func aLockedOutboxKeepsItsDraft() async {
        let outbox = Outbox()
        outbox.typed = "on its way"
        await outbox.send { _ in
            #expect(outbox.takeDraft() == nil)
            #expect(outbox.typed == "on its way")
        }
    }

    @Test func aDisconnectedBriefKeepsOnlyWhatWasLoaded() throws {
        let brief = try #require(
            LoadedBrief(
                TalkBrief(
                    session: "s1", briefedAt: nil, brief: "All quiet", preparing: false, error: nil)
            ))
        let interrupted: [(LoadedBrief?) -> BriefStatus] = [
            { .loading(existing: $0, request: .retryFailed, machine: "mac") },
            { .preparing(existing: $0) },
            { .failed(existing: $0, message: "connection lost") },
        ]
        for status in interrupted {
            #expect(status(brief).disconnected == .ready(brief))
            #expect(status(nil).disconnected == .empty)
        }
        #expect(BriefStatus.ready(brief).disconnected == .ready(brief))
        #expect(BriefStatus.empty.disconnected == .empty)
    }

    @Test func offlineHostBannerShowsRetryOnlyWhenUnreachedWithoutSwitch() {
        let unreached = AwayMachine(name: "mac", via: "hub", status: offlineAway)
        let reaching = AwayMachine(name: "mac", via: "hub", status: .reaching)
        let switchAction = HostSwitchAction(target: "linux") {}

        #expect(OfflineHostBanner(away: unreached, switchAction: nil) { _ in }.showsRetry)
        #expect(!OfflineHostBanner(away: reaching, switchAction: nil) { _ in }.showsRetry)
        #expect(!OfflineHostBanner(away: unreached, switchAction: switchAction) { _ in }.showsRetry)
    }

    @Test func machineReachPickerTitleAndSymbolMatchReachabilityStates() {
        let online = reach("mac", reached: .reached)
        #expect(online.pickerTitle == "mac · Online")
        #expect(online.reached.pickerSymbol == "checkmark.circle")

        let reaching = reach("linux", reached: .reaching)
        #expect(reaching.pickerTitle == "linux · Reaching…")
        #expect(reaching.reached.pickerSymbol == "arrow.clockwise")

        let unreached = reach("box", reached: offline)
        #expect(unreached.pickerTitle == "box · Offline")
        #expect(unreached.reached.pickerSymbol == "wifi.exclamationmark")
    }

    @Test func composerAvailabilityGatesSendAndRetryOnReachabilityWhileKeepingDictationEnabled() {
        let reached = ComposerAvailability(busy: false, reach: reach("mac", reached: .reached))
        #expect(reached.canSend)
        #expect(reached.canDictate)
        #expect(reached.canRetry)

        let reaching = ComposerAvailability(busy: false, reach: reach("mac", reached: .reaching))
        #expect(!reaching.canSend)
        #expect(reaching.canDictate)
        #expect(!reaching.canRetry)

        let unreached = ComposerAvailability(busy: false, reach: reach("mac", reached: offline))
        #expect(!unreached.canSend)
        #expect(unreached.canDictate)
        #expect(!unreached.canRetry)

        let missing = ComposerAvailability(busy: false, reach: nil)
        #expect(!missing.canSend)
        #expect(missing.canDictate)
        #expect(!missing.canRetry)
    }

    @Test func composerAvailabilityDisablesSendDictationAndRetryWhileBusy() {
        let states: [MachineReach?] = [
            reach("mac", reached: .reached),
            reach("mac", reached: .reaching),
            reach("mac", reached: offline),
            nil,
        ]
        for state in states {
            let availability = ComposerAvailability(busy: true, reach: state)
            #expect(!availability.canSend)
            #expect(!availability.canDictate)
            #expect(!availability.canRetry)
        }
    }

    @Test func composerAvailabilityReenablesSendAndRetryWhenHostReconnects() {
        let away = ComposerAvailability(busy: false, reach: reach("mac", reached: offline))
        #expect(!away.canSend)
        #expect(!away.canRetry)
        #expect(away.canDictate)

        let back = ComposerAvailability(busy: false, reach: reach("mac", reached: .reached))
        #expect(back.canSend)
        #expect(back.canRetry)
        #expect(back.canDictate)
        #expect(back != away)
    }
}
