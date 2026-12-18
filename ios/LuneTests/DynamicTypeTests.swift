import SwiftUI
import Testing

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
            #expect(AdaptiveLineLimit.resolved(nil, for: size) == nil)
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
            #expect(AdaptiveLineLimit.resolved(nil, for: size) == nil)
        }
    }
}
