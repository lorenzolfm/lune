import Foundation
import LunePhone
import Testing

@testable import Lune

private struct Unreached: Error {}

@MainActor
struct AskTurnTests {
    @Test func aRestartedTurnMovesToTheEndWithNothingOfItsFailure() throws {
        let marked = Marked(issues: [], pulls: [])
        let failed = AskTurn(
            words: "Tackle #7", tackles: marked, steps: [.said(text: "half")],
            stopped: .failed("out of reach"))
        let later = AskTurn(words: "and then", stopped: .cancelled)
        var turns = [failed, later]

        let restarted = turns.restart(failed)
        let index = try #require(restarted)

        #expect(index == 1)
        #expect(turns.map(\.words) == ["and then", "Tackle #7"])
        #expect(turns[index].id != failed.id)
        #expect(turns[index].tackles == marked)
        #expect(turns[index].steps.isEmpty)
        #expect(turns[index].stopped == nil)
    }

    @Test func aCancelledTurnRestartsAtTheEndWithNoStepsOrStop() throws {
        let marked = Marked(issues: [], pulls: [])
        let cancelled = AskTurn(
            words: "Cancel #9", tackles: marked, steps: [.said(text: "partial")],
            stopped: .cancelled)
        let answered = AskTurn(words: "done")
        var turns = [cancelled, answered]

        let restarted = turns.restart(cancelled)
        let index = try #require(restarted)

        #expect(index == 1)
        #expect(turns.map(\.words) == ["done", "Cancel #9"])
        #expect(turns[index].id != cancelled.id)
        #expect(turns[index].tackles == marked)
        #expect(turns[index].steps.isEmpty)
        #expect(turns[index].stopped == nil)
    }

    @Test func onlyAStoppedTurnRestarts() {
        let answered = AskTurn(words: "answered")
        var turns = [answered]

        for turn in [
            answered,
            AskTurn(words: "gone failed", stopped: .failed("why")),
            AskTurn(words: "gone cancelled", stopped: .cancelled),
        ] {
            let restarted = turns.restart(turn)
            #expect(restarted == nil, "\(turn.words)")
        }
        #expect(turns.map(\.id) == [answered.id])
    }

    @Test func wordsWhoseSendIsCancelledStayInTheBoxWithNoFailure() async {
        let outbox = Outbox()
        outbox.typed = "keep me"
        let (entered, enter) = AsyncStream<Void>.makeStream()
        let sending = Task {
            await outbox.send { _ in
                enter.yield()
                try? await Task.sleep(for: .seconds(600))
                throw Unreached()
            }
        }
        for await _ in entered { break }
        #expect(outbox.locked)
        sending.cancel()
        let outcome = await sending.value

        #expect(outcome == .cancelled)
        #expect(outbox.outgoing == .typing)
        #expect(outbox.typed == "keep me")
        #expect(outbox.ready)
    }

    @Test func wordsThatFailOnTheirOwnSayWhy() async {
        let outbox = Outbox()
        outbox.typed = "keep me"
        await outbox.send { _ in throw Unreached() }

        guard case .failed(let words, _) = outbox.outgoing else {
            Issue.record("expected a failure, not \(outbox.outgoing)")
            return
        }
        #expect(words == "keep me")
        #expect(outbox.typed == "keep me")
    }

    @Test func listenerCancelAllCancelsActiveSendingAndListeningTasks() async {
        let listener = AskListener()
        let listeningTask = Task<Void, Never> {
            try? await Task.sleep(for: .seconds(600))
        }
        let sendingTask = Task<Void, Never> {
            try? await Task.sleep(for: .seconds(600))
        }
        listener.listening = listeningTask
        listener.sending = sendingTask

        listener.cancelAll()

        #expect(listener.listening == nil)
        #expect(listener.sending == nil)
        #expect(listeningTask.isCancelled)
        #expect(sendingTask.isCancelled)
        await listeningTask.value
        await sendingTask.value
    }

    @Test func cancelActiveTurnConfirmationInvokesAction() {
        var cancelled = false
        let confirmation = DestructiveConfirmation.cancelActiveTurn {
            cancelled = true
        }

        #expect(!confirmation.title.isEmpty)
        #expect(!confirmation.actionTitle.isEmpty)
        #expect(!confirmation.message.isEmpty)
        confirmation.action()
        #expect(cancelled)
    }

    @Test func idleDismissalSkipsConfirmationAndDismissesImmediately() {
        var events: [String] = []
        let confirmation = AskConfirmation.closing(busy: false) {
            events.append("dismiss")
        }

        #expect(confirmation == nil)
        #expect(events == ["dismiss"])
    }

    @Test func busyDismissalRequiresCancelActiveTurnConfirmationBeforeDismissing() throws {
        var events: [String] = []
        let pending = AskConfirmation.closing(busy: true) {
            events.append("dismiss")
        }
        let item = try #require(pending)
        let confirmation = item.confirmation(
            cancel: { events.append("cancel") },
            dismiss: { events.append("dismiss") },
            switchHost: { _ in events.append("switch") }
        )
        let expected = DestructiveConfirmation.cancelActiveTurn(action: {})

        #expect(item == .close)
        #expect(events.isEmpty)
        #expect(confirmation.title == expected.title)
        #expect(confirmation.actionTitle == expected.actionTitle)
        #expect(confirmation.message == expected.message)

        confirmation.action()
        #expect(events == ["cancel", "dismiss"])
    }

    @Test func talkHostSwitchRejectsEmptySameMissingAndNoCurrentHosts() {
        let machines = [
            MachineReach(name: "alpha", via: "alpha", reached: .reached),
            MachineReach(name: "beta", via: "beta", reached: .reached),
        ]

        #expect(TalkHostSwitch(to: "", from: "alpha", in: machines) == nil)
        #expect(TalkHostSwitch(to: "alpha", from: "alpha", in: machines) == nil)
        #expect(TalkHostSwitch(to: "gamma", from: "alpha", in: machines) == nil)
        #expect(TalkHostSwitch(to: "beta", from: nil, in: machines) == nil)
        #expect(TalkHostSwitch(to: "beta", from: "", in: machines) == nil)
        #expect(TalkHostSwitch(to: "beta", from: "missing", in: machines) == nil)
        #expect(TalkHostSwitch(to: "beta", from: "alpha", in: []) == nil)
        #expect(TalkHostSwitch(to: "beta", from: "alpha", in: machines)?.target == "beta")
    }

    @Test func idleHostSwitchSkipsConfirmationAndSwitchesImmediately() throws {
        let machines = [
            MachineReach(name: "alpha", via: "alpha", reached: .reached),
            MachineReach(name: "beta", via: "beta", reached: .reached),
        ]
        let hostSwitch = try #require(TalkHostSwitch(to: "beta", from: "alpha", in: machines))
        var switched: [String] = []

        let confirmation = AskConfirmation.switching(hostSwitch, busy: false) {
            switched.append(hostSwitch.target)
        }

        #expect(confirmation == nil)
        #expect(switched == ["beta"])
    }

    @Test func busyHostSwitchRequiresConfirmationBeforeSwitching() throws {
        let machines = [
            MachineReach(name: "alpha", via: "alpha", reached: .reached),
            MachineReach(name: "beta", via: "beta", reached: .reached),
        ]
        let hostSwitch = try #require(TalkHostSwitch(to: "beta", from: "alpha", in: machines))
        var events: [String] = []

        let pending = AskConfirmation.switching(hostSwitch, busy: true) {
            events.append("immediate")
        }
        let item = try #require(pending)
        let confirmation = item.confirmation(
            cancel: { events.append("cancel") },
            dismiss: { events.append("dismiss") },
            switchHost: { events.append("switch:\($0.target)") }
        )

        #expect(item == .switchHost(hostSwitch))
        #expect(events.isEmpty)
        #expect(confirmation.title == "Switch to beta?")
        #expect(confirmation.actionTitle == "Cancel turn and switch")
        #expect(confirmation.message.contains("beta"))
        #expect(confirmation.message.lowercased().contains("cancel"))
        #expect(confirmation.message.lowercased().contains("transcript"))

        confirmation.action()
        #expect(events == ["switch:beta"])
    }

    @Test func pendingConfirmationDropsRemovedOrCurrentHostSwitchWhileKeepingClose() throws {
        let alpha = MachineReach(name: "alpha", via: "alpha", reached: .reached)
        let beta = MachineReach(name: "beta", via: "beta", reached: .reached)
        let hostSwitch = try #require(TalkHostSwitch(to: "beta", from: "alpha", in: [alpha, beta]))
        let switchPending = AskConfirmation.switchHost(hostSwitch)

        #expect(switchPending.valid(for: "alpha", in: [alpha, beta]) == switchPending)
        #expect(switchPending.valid(for: "alpha", in: [alpha]) == nil)
        #expect(switchPending.valid(for: "beta", in: [alpha, beta]) == nil)
        #expect(switchPending.valid(for: nil, in: []) == nil)

        #expect(AskConfirmation.close.valid(for: "alpha", in: [alpha]) == .close)
        #expect(AskConfirmation.close.valid(for: nil, in: []) == .close)
    }
}

extension AskTurnTests {
    @Test func appendingStepsParsesEachSaidStepOnceAndFallsBackOnMalformedMarkdown() throws {
        var turn = AskTurn(words: "stream")
        var parseCount = 0

        for index in 0..<20 {
            turn.append(.said(text: "Step **\(index)** with `code`\nline")) { text in
                parseCount += 1
                return StepMarkdown.parse(text)
            }
        }
        turn.append(.ran(id: "r1", command: "ls -la")) { text in
            parseCount += 1
            return StepMarkdown.parse(text)
        }
        turn.append(.denied(id: "d1")) { text in
            parseCount += 1
            return StepMarkdown.parse(text)
        }

        #expect(parseCount == 20)
        #expect(turn.steps.count == 22)
        #expect(turn.steps.map(\.id) == Array(0..<22))

        let first = try #require(turn.steps.first)
        guard case .said(let rawText, let rendered) = first.content else {
            Issue.record("expected .said content for first step")
            return
        }
        #expect(rawText == "Step **0** with `code`\nline")
        #expect(String(rendered.characters) == "Step 0 with code\nline")

        let malformed = "**unclosed [link(https://example.com"
        #expect(String(StepMarkdown.parse(malformed).characters) == malformed)

        var receivedSyntax: AttributedString.MarkdownParsingOptions.InterpretedSyntax?
        let fallback = StepMarkdown.parse("plain **fallback**") { _, options in
            receivedSyntax = options.interpretedSyntax
            throw Unreached()
        }
        #expect(receivedSyntax == .inlineOnlyPreservingWhitespace)
        #expect(fallback == AttributedString("plain **fallback**"))
    }

    @Test func turnViewsTrackStepsAndStopsOnTheSameTurn() throws {
        var active = AskTurn(words: "current", steps: [.said(text: "Done **now**")])
        let before = active
        let exchange = ChatExchange(turn: before, harness: .claudeCode)
        let section = TurnSection(turn: before)

        #expect(exchange == ChatExchange(turn: active, harness: .claudeCode))
        #expect(section == TurnSection(turn: active))
        #expect(exchange != ChatExchange(turn: active, harness: .codex))
        #expect(TurnStopActionsNotice(turn: active) == nil)

        active.append(.said(text: "streaming"))
        #expect(active.id == before.id)
        #expect(before.steps.count == 1)
        #expect(active.steps.map(\.id) == [0, 1])
        #expect(exchange != ChatExchange(turn: active, harness: .claudeCode))
        #expect(section != TurnSection(turn: active))

        let first = try #require(before.steps.first)
        let unchanged = try #require(active.steps.first)
        let changed = TurnStep(id: first.id, step: .said(text: "different"))
        #expect(StepRow(step: first) == StepRow(step: unchanged))
        #expect(StepRow(step: first) != StepRow(step: changed))

        let streaming = active
        active.stopped = .cancelled
        #expect(
            ChatExchange(turn: streaming, harness: .claudeCode)
                != ChatExchange(turn: active, harness: .claudeCode))
        #expect(TurnSection(turn: streaming) != TurnSection(turn: active))
    }

    @Test func stoppedTurnsOnlyOfferAvailableActions() throws {
        let turn = AskTurn(words: "retry me", stopped: .failed("offline"))
        let stopped = try #require(TurnStopActionsNotice(turn: turn))
        let unavailable = stopped.notice(using: TurnActions(retry: nil, edit: nil))
        #expect(unavailable.retry == nil)
        #expect(unavailable.edit == nil)

        var retried: [UUID] = []
        var edited: [String] = []
        let actions = TurnActions(
            retry: { retried.append($0.id) },
            edit: { edited.append($0) }
        )
        let available = stopped.notice(using: actions)
        available.retry?()
        available.edit?()
        #expect(retried == [turn.id])
        #expect(edited == ["retry me"])

        let marked = Marked(issues: [], pulls: [])
        let tackle = AskTurn(words: "tackle", tackles: marked, stopped: .cancelled)
        let cancelled = try #require(TurnStopActionsNotice(turn: tackle))
        let notice = cancelled.notice(using: actions)
        #expect(notice.edit == nil)
        notice.retry?()
        #expect(retried == [turn.id, tackle.id])
    }
}
