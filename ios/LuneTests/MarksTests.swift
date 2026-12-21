import LunePhone
import Testing

@testable import Lune

@MainActor
struct MarksTests {
    @Test func newBadgeUsesAccentPill() {
        guard case .pill(let pill) = BadgeMark(badge: .new) else {
            Issue.record("Expected a New pill")
            return
        }
        #expect(pill.text == "New")
        #expect(pill.hue == .accent)
    }

    @Test func busyBadgeUsesYellowPill() {
        guard case .pill(let pill) = BadgeMark(badge: .busy) else {
            Issue.record("Expected a Busy pill")
            return
        }
        #expect(pill.text == "Busy")
        #expect(pill.hue == .yellow)
    }

    @Test func waitingBadgeUsesOneCountForTextAndSpokenLabel() {
        guard case .waiting(let badge) = BadgeMark(badge: .waiting(count: 3)) else {
            Issue.record("Expected a waiting count")
            return
        }
        #expect(badge.text == "●3")
        #expect(badge.accessibilityLabel == "3 waiting")
    }
}
