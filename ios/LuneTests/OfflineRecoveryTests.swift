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

            thread.send(using: luned, announcements: AnnouncementBus(deliver: { _ in }))

            #expect(!thread.busy)
            #expect(thread.outbox.typed == "ship the fix")
            #expect(thread.outbox.outgoing == .typing)
        }
    }
}

private final class ObserverStore {
    var value: [Observer] = []
}

nonisolated private final class FakeTelling: Telling, @unchecked Sendable {
    private let machineID: UInt64?

    init(id: UInt64? = nil) {
        self.machineID = id
        super.init(noHandle: .init())
    }

    required init(unsafeFromHandle handle: UInt64) {
        self.machineID = nil
        super.init(unsafeFromHandle: handle)
    }

    override func id() -> UInt64? { machineID }
}

extension OfflineRecoveryTests {
    @Test func listingRetryAnnouncementsUseLowPriorityProgressCopy() {
        #expect(
            Spoken.retryingProjects(on: "mac")
                == Spoken("Retrying project list on mac…", .low)
        )
        #expect(
            Spoken.retryingWorktrees(in: "lune")
                == Spoken("Retrying worktrees in lune…", .low)
        )
    }

    @Test func refreshHostSettlesOnUpdateAndLoss() async throws {
        try await withObservedLuned(host: "mac") { luned, observers in
            observers.value[0].changed(telling: FakeTelling(id: 1))
            await waitUntil { luned.reaches.first?.reached == .reached }

            let reissue = Task { await luned.refreshHost(via: "mac", timeout: .seconds(10)) }
            await waitUntil { observers.value.count == 2 }
            observers.value[1].changed(telling: FakeTelling(id: 1))
            await reissue.value
            #expect(luned.reaches.first?.reached == .reached)

            let lost = Task { await luned.refreshHost(via: "mac", timeout: .seconds(10)) }
            await waitUntil { observers.value.count == 3 }
            observers.value[2].lost(why: Explained("offline"))
            await lost.value
            #expect(luned.reaches.first?.reached.isReached == false)

            let restart = Task { await luned.refreshHost(via: "mac", timeout: .seconds(10)) }
            await waitUntil { observers.value.count == 4 }
            #expect(luned.reaches.first?.reached == .reaching)
            observers.value[3].changed(telling: FakeTelling(id: 1))
            await restart.value
            #expect(luned.reaches.first?.reached == .reached)
        }
    }

    @Test func refreshHostSettlesOnTimeoutRemoveAndUnwatch() async throws {
        try await withObservedLuned(host: "mac") { luned, observers in
            let timeout: Duration = .milliseconds(30)
            let waited = await ContinuousClock().measure {
                await luned.refreshHost(via: "mac", timeout: timeout)
            }
            #expect(waited >= timeout)

            let removing = Task { await luned.refreshHost(via: "mac", timeout: .seconds(10)) }
            await Task.yield()
            luned.remove("mac")
            await removing.value

            try luned.add("linux")
            await waitUntil { observers.value.count == 2 }
            let unwatching = Task { await luned.refreshHost(via: "linux", timeout: .seconds(10)) }
            await Task.yield()
            luned.unwatch()
            await unwatching.value
        }
    }

    private func withObservedLuned(
        host: String,
        _ body: (Luned, ObserverStore) async throws -> Void
    ) async throws {
        let suiteName = "lune-tests-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }
        let observers = ObserverStore()
        let luned = Luned(
            defaults: defaults,
            visitsPersistence: VisitsPersistence(delay: .milliseconds(400), write: { _ in }),
            gatherWindow: .milliseconds(10),
            initialVisits: FakeVisits(),
            gatherCompute: { _ in nil })
        luned.startWatch = { _, observer in observers.value.append(observer) }
        try luned.add(host)
        luned.watch()
        defer { luned.unwatch() }
        await waitUntil { observers.value.count == 1 }
        try await body(luned, observers)
    }

    private func waitUntil(_ condition: () -> Bool) async {
        for _ in 0..<100 where !condition() {
            await Task.yield()
        }
        #expect(condition())
    }
}
