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
        #expect(turn.renderedSteps.count == 22)
        #expect(turn.renderedSteps.map(\.id) == Array(0..<22))

        let first = try #require(turn.renderedSteps.first)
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

    @Test func chatExchangeTurnSectionAndStepRowEqualityReflectOnlyVisibleState() throws {
        let completed = AskTurn(words: "earlier", steps: [.said(text: "Done **now**")])
        var active = AskTurn(words: "current")

        let exchangeBefore = ChatExchange(
            turn: completed, harness: .claudeCode, canRetry: false, canEdit: true)
        let sectionBefore = TurnSection(turn: completed, canRetry: false, canEdit: true)

        active.append(.said(text: "streaming"))

        let exchangeAfter = ChatExchange(
            turn: completed, harness: .claudeCode, canRetry: false, canEdit: true)
        let sectionAfter = TurnSection(turn: completed, canRetry: false, canEdit: true)

        #expect(exchangeBefore == exchangeAfter)
        #expect(sectionBefore == sectionAfter)
        #expect(
            exchangeBefore
                != ChatExchange(
                    turn: completed, harness: .codex, canRetry: false, canEdit: true))
        #expect(
            exchangeBefore
                != ChatExchange(
                    turn: completed, harness: .claudeCode, canRetry: true, canEdit: true))
        #expect(
            exchangeBefore
                != ChatExchange(
                    turn: completed, harness: .claudeCode, canRetry: false, canEdit: false))
        #expect(
            exchangeBefore
                != ChatExchange(
                    turn: active, harness: .claudeCode, canRetry: false, canEdit: true))
        #expect(sectionBefore != TurnSection(turn: completed, canRetry: true, canEdit: true))
        #expect(sectionBefore != TurnSection(turn: completed, canRetry: false, canEdit: false))
        #expect(sectionBefore != TurnSection(turn: active, canRetry: false, canEdit: true))

        let firstStep = try #require(completed.renderedSteps.first)
        let activeStep = try #require(active.renderedSteps.first)
        #expect(StepRow(step: firstStep) == StepRow(step: firstStep))
        #expect(StepRow(step: firstStep) != StepRow(step: activeStep))
    }

    @Test func turnActionsRoutesRetryAndEditHandlers() {
        let turn = AskTurn(words: "retry me", stopped: .failed("offline"))
        TurnActions.none.retry(turn)
        TurnActions.none.edit(turn.words)

        var retried: [UUID] = []
        var edited: [String] = []
        let actions = TurnActions(
            retry: { retried.append($0.id) },
            edit: { edited.append($0) }
        )

        actions.retry(turn)
        actions.edit(turn.words)

        #expect(retried == [turn.id])
        #expect(edited == ["retry me"])
    }
}
