import LunePhone
import Testing

@testable import Lune

@MainActor
struct MarksTests {
    @Test func newDotUsesVisibleNewPillWithAccentHue() {
        #expect(NewDot.label == "New")
        #expect(NewDot.hue == .accent)

        let pill = StatusPill(NewDot.label, hue: NewDot.hue)
        #expect(pill.text == "New")
        #expect(pill.hue == .accent)
    }

    @Test func badgeMarkMapsNewAndBusyToDistinctTextPills() {
        let newPresentation = BadgeMark.presentation(for: .new)
        #expect(newPresentation == .new)
        #expect(newPresentation.text == "New")
        #expect(newPresentation.accessibilityLabel == "New")

        let busyPresentation = BadgeMark.presentation(for: .busy)
        #expect(busyPresentation == .pill(text: "Busy", hue: .yellow))
        #expect(busyPresentation.text == "Busy")
        #expect(busyPresentation.accessibilityLabel == "Busy")

        #expect(newPresentation.text != busyPresentation.text)
    }

    @Test func badgeMarkKeepsWaitingCountTextAndSpokenLabel() {
        let waiting = BadgeMark.presentation(for: .waiting(count: 3))
        #expect(waiting == .waiting(text: "●3", accessibilityLabel: "3 waiting"))
        #expect(waiting.text == "●3")
        #expect(waiting.accessibilityLabel == "3 waiting")
    }
}
