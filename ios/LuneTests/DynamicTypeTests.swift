import SwiftUI
import Testing
import UIKit

@testable import Lune

@MainActor
struct DynamicTypeTests {
    @Test func adaptiveLineLimitKeepsStandardLimitBelowAccessibilitySizes() {
        let standardSizes: [DynamicTypeSize] = [
            .xSmall,
            .small,
            .medium,
            .large,
            .xLarge,
            .xxLarge,
            .xxxLarge,
        ]
        for size in standardSizes {
            #expect(AdaptiveLineLimit.resolved(2, for: size) == 2)
            #expect(AdaptiveLineLimit.resolved(1, for: size) == 1)
        }
    }

    @Test func adaptiveLineLimitRemovesLimitAtAccessibilitySizes() {
        let accessibilitySizes: [DynamicTypeSize] = [
            .accessibility1,
            .accessibility2,
            .accessibility3,
            .accessibility4,
            .accessibility5,
        ]
        for size in accessibilitySizes {
            #expect(AdaptiveLineLimit.resolved(2, for: size) == nil)
            #expect(AdaptiveLineLimit.resolved(1, for: size) == nil)
        }
    }

    @Test func dictationListeningDotBaseMetricScalesWithDynamicType() {
        let base = DictationStatusStrip.listeningDotBaseSize
        let metrics = UIFontMetrics(forTextStyle: .caption1)
        let standardTraits = UITraitCollection(
            preferredContentSizeCategory: UIContentSizeCategory(.large))
        let accessibilityTraits = UITraitCollection(
            preferredContentSizeCategory: UIContentSizeCategory(.accessibility5))

        let standardScaled = metrics.scaledValue(for: base, compatibleWith: standardTraits)
        let accessibilityScaled = metrics.scaledValue(
            for: base, compatibleWith: accessibilityTraits)

        #expect(base == 8)
        #expect(standardScaled == base)
        #expect(accessibilityScaled > standardScaled)

        let standardHost = UIHostingController(
            rootView: DictationStatusStrip(state: .listening).dynamicTypeSize(.large))
        let accessibilityHost = UIHostingController(
            rootView: DictationStatusStrip(state: .listening).dynamicTypeSize(.accessibility5))
        let bounds = CGSize(width: 320, height: CGFloat.greatestFiniteMagnitude)
        let standardSize = standardHost.sizeThatFits(in: bounds)
        let accessibilitySize = accessibilityHost.sizeThatFits(in: bounds)

        #expect(accessibilitySize.width > standardSize.width)
        #expect(accessibilitySize.height > standardSize.height)
    }

    private final class ScreenCardState {
        var expanded = true
        var wrapped = true
    }

    @Test func agentScreenCardPreservesWrapToggleState() {
        let state = ScreenCardState()
        let card = AgentScreenCard(
            screen: "line one\nline two",
            isExpanded: Binding(get: { state.expanded }, set: { state.expanded = $0 }),
            wrapScreen: Binding(get: { state.wrapped }, set: { state.wrapped = $0 })
        )

        #expect(Palette.Spacing.touchTarget == 44)
        #expect(card.wrapScreen)

        card.wrapScreen.toggle()
        #expect(!state.wrapped)
        #expect(!card.wrapScreen)

        let unwrappedHost = UIHostingController(rootView: card)
        let unwrappedSize = unwrappedHost.sizeThatFits(
            in: CGSize(width: 320, height: CGFloat.greatestFiniteMagnitude))
        #expect(unwrappedSize.width > 0)
        #expect(unwrappedSize.height >= Palette.Spacing.touchTarget)

        card.wrapScreen.toggle()
        #expect(state.wrapped)
        #expect(card.wrapScreen)

        let wrappedHost = UIHostingController(rootView: card)
        let wrappedSize = wrappedHost.sizeThatFits(
            in: CGSize(width: 320, height: CGFloat.greatestFiniteMagnitude))
        #expect(wrappedSize.width > 0)
        #expect(wrappedSize.height >= Palette.Spacing.touchTarget)
    }
}
