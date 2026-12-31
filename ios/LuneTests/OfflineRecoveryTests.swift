import Foundation
import LunePhone
import SwiftUI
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

        let unreachedBanner = OfflineHostBanner(away: unreached, switchAction: nil) { _ in }
        #expect(unreachedBanner.showsRetry(directReach: offline))
        #expect(!unreachedBanner.showsRetry(directReach: .reached))
        #expect(!unreachedBanner.showsRetry(directReach: .reaching))
        #expect(!unreachedBanner.showsRetry(directReach: nil))

        let reachingBanner = OfflineHostBanner(away: reaching, switchAction: nil) { _ in }
        #expect(!reachingBanner.showsRetry(directReach: offline))
        #expect(!reachingBanner.showsRetry(directReach: .reaching))

        let switchBanner = OfflineHostBanner(
            away: unreached, switchAction: switchAction
        ) { _ in }
        #expect(!switchBanner.showsRetry(directReach: offline))
    }

    @Test func offlineHostBannerSuppressesEmbeddedReachWordsRetryForDirectHosts() {
        let directUnreached = AwayMachine(name: "mac", via: "mac", status: offlineAway)
        let directReaching = AwayMachine(name: "mac", via: "mac", status: .reaching)
        let switchAction = HostSwitchAction(target: "linux") {}

        let retryOnly = OfflineHostBanner(away: directUnreached, switchAction: nil) { _ in }
        #expect(retryOnly.showsRetry(directReach: offline))
        #expect(!retryOnly.reachWords.showsInlineRetry(directReach: offline))

        let switchOnly = OfflineHostBanner(
            away: directUnreached, switchAction: switchAction
        ) { _ in }
        #expect(!switchOnly.showsRetry(directReach: offline))
        #expect(!switchOnly.reachWords.showsInlineRetry(directReach: offline))

        let reaching = OfflineHostBanner(away: directReaching, switchAction: nil) { _ in }
        #expect(!reaching.showsRetry(directReach: .reaching))
        #expect(!reaching.reachWords.showsInlineRetry(directReach: .reaching))
    }

    @Test func aRelayedMachineHasNoDirectReachButItsRelayDoes() async throws {
        let relayed = Machine(
            name: "mac", at: At(via: "hub", on: "mac"), reached: offline,
            mainOrchestrator: nil, held: .kept(projects: []),
            tally: Tally(waiting: 0, dots: 0, busy: 0))
        try await withLuned(watching: "hub", machines: [relayed]) { luned in
            let away = try #require(luned.machineReaches.first?.away)
            #expect(away.name == "mac")
            #expect(luned.directReach(via: away.via) == .reaching)
            #expect(luned.directReach(via: away.name) == nil)
        }
    }

    @Test func reachWordsInlineRetryDefaultsToDirectUnreachedHostsOnly() {
        let defaultWords = ReachWords(reached: offline, via: "mac")
        #expect(defaultWords.showsInlineRetry(directReach: offline))
        #expect(!defaultWords.showsInlineRetry(directReach: .reached))
        #expect(!defaultWords.showsInlineRetry(directReach: .reaching))
        #expect(!defaultWords.showsInlineRetry(directReach: nil))

        let suppressed = ReachWords(reached: offline, via: "mac", showsRetry: false)
        #expect(!suppressed.showsInlineRetry(directReach: offline))

        let reaching = ReachWords(reached: .reaching, via: "mac")
        #expect(!reaching.showsInlineRetry(directReach: offline))

        let reached = ReachWords(reached: .reached, via: "mac")
        #expect(!reached.showsInlineRetry(directReach: offline))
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
}

extension OfflineRecoveryTests {
    @Test func offlineMachinesSectionKeepsOnlyAwayMachinesWithMatchingSymbols() {
        let section = OfflineMachinesSection(reaches: [
            reach("mac", reached: .reached),
            reach("linux", via: "hub", reached: .reaching),
            reach("box", via: "hub", reached: offline),
        ])
        #expect(
            section.away == [
                AwayMachine(name: "linux", via: "hub", status: .reaching),
                AwayMachine(name: "box", via: "hub", status: offlineAway),
            ]
        )
        #expect(
            section.away.map(\.status.indicatorSymbol) == [
                "arrow.clockwise",
                "wifi.exclamationmark",
            ]
        )
    }

    @Test func anIdleComposerOnlyDraftsUntilItsMachineIsReached() {
        for away in [reach("mac", reached: .reaching), reach("mac", reached: offline), nil] {
            #expect(ComposerAccess(busy: false, reach: away) == .draftOnly)
        }
        #expect(ComposerAccess(busy: false, reach: reach("mac")) == .full)
    }

    @Test func aBusyComposerIsLockedWhateverItsMachineReach() {
        let reaches = [
            reach("mac"), reach("mac", reached: .reaching), reach("mac", reached: offline), nil,
        ]
        for reach in reaches {
            #expect(ComposerAccess(busy: true, reach: reach) == .locked)
        }
    }

    @Test func draftingKeepsDictationButNotSending() {
        #expect(ComposerAccess.full.canSend && ComposerAccess.full.canDictate)
        #expect(!ComposerAccess.draftOnly.canSend && ComposerAccess.draftOnly.canDictate)
        #expect(!ComposerAccess.locked.canSend && !ComposerAccess.locked.canDictate)
    }

    @Test func aChatDoesNotSendToAMachineThatIsNotReached() async throws {
        let away = emptyMachine("mac", reached: offline)
        try await withLuned(watching: "mac", machines: [away]) { luned in
            let thread = ChatThread(machine: "mac", harness: .claudeCode)
            thread.outbox.typed = "ship the fix"

            thread.send(
                using: luned, announcements: AnnouncementBus(deliver: { _ in }), surface: UUID())

            #expect(!thread.busy)
            #expect(thread.outbox.typed == "ship the fix")
            #expect(thread.outbox.outgoing == .typing)
        }
    }

    @Test func offlineHostBannerRetryFiresLightImpactHapticWhenEligible() {
        let unreached = AwayMachine(name: "mac", via: "hub", status: offlineAway)
        var retried: [String] = []
        let banner = OfflineHostBanner(away: unreached, switchAction: nil) { retried.append($0) }
        let sensory = SensoryBus()

        #expect(banner.triggerRetry(directReach: offline, sensory: sensory))
        #expect(retried == ["hub"])
        #expect(sensory.cue.feedback == .impact(weight: .light))
    }

    @Test func offlineHostBannerRetryEmitsNoHapticWhenHiddenOrIneligible() {
        let unreached = AwayMachine(name: "mac", via: "hub", status: offlineAway)
        let reaching = AwayMachine(name: "mac", via: "hub", status: .reaching)
        let switchAction = HostSwitchAction(target: "linux") {}
        var retried: [String] = []

        let unreachedBanner = OfflineHostBanner(away: unreached, switchAction: nil) {
            retried.append($0)
        }
        let reachingBanner = OfflineHostBanner(away: reaching, switchAction: nil) {
            retried.append($0)
        }
        let switchBanner = OfflineHostBanner(away: unreached, switchAction: switchAction) {
            retried.append($0)
        }

        let cases: [(OfflineHostBanner, Reached?)] = [
            (unreachedBanner, .reached),
            (unreachedBanner, .reaching),
            (unreachedBanner, nil),
            (reachingBanner, offline),
            (reachingBanner, .reaching),
            (switchBanner, offline),
        ]

        for (banner, directReach) in cases {
            let sensory = SensoryBus()
            #expect(!banner.triggerRetry(directReach: directReach, sensory: sensory))
            #expect(sensory.cue == SensoryCue())
        }
        #expect(retried.isEmpty)
    }

    @Test func offlineHostBannerCapsEmbeddedReachWordsDetailHeight() {
        let unreached = AwayMachine(name: "mac", via: "mac", status: offlineAway)
        let banner = OfflineHostBanner(away: unreached, switchAction: nil) { _ in }
        let unconstrained = ReachWords(reached: offline, via: "mac")

        #expect(banner.reachWords.detailMaxHeight == OfflineHostBanner.detailMaxHeight)
        #expect(OfflineHostBanner.detailMaxHeight > 0)
        #expect(unconstrained.detailMaxHeight == nil)
    }
}
