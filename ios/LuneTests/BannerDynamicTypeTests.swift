import LunePhone
import SwiftUI
import Testing
import UIKit

@testable import Lune

@MainActor
struct BannerDynamicTypeTests {
    private static let narrow = CGSize(width: 320, height: CGFloat.greatestFiniteMagnitude)
    private static let accessibilitySizes: [DynamicTypeSize] = [.accessibility1, .accessibility5]

    @Test func errorBannerKeepsCloseButtonInlineAndFitsAtAccessibilityDynamicType() {
        assertInlineBannerLayout(
            banner: { ErrorBanner($0, dismiss: {}) },
            content: {
                ErrorNotice($0).font(.caption).fixedSize(horizontal: false, vertical: true)
            },
            wrappingText:
                "Could not connect to the terminal because the daemon rejected the request",
            shortText: "Lost"
        )
    }

    @Test func launchWarningRowKeepsCloseButtonInlineAndFitsAtAccessibilityDynamicType() {
        assertInlineBannerLayout(
            banner: { LaunchWarningRow(warning: Self.warning(text: $0), onDismiss: {}) },
            content: { text in
                VStack(alignment: .leading, spacing: Palette.Spacing.rowStack) {
                    MachineChip(name: Self.warning(text: text).machine)
                        .font(Palette.Typography.metadata)
                    Label(text, systemImage: "exclamationmark.triangle")
                        .font(Palette.Typography.rowSubtitle)
                        .fixedSize(horizontal: false, vertical: true)
                }
            },
            wrappingText:
                "MCP server startup failed because the configured binary could not be executed",
            shortText: "Off"
        )
    }

    private static func warning(text: String) -> LaunchWarning {
        LaunchWarning(machine: "mac", pid: 42, number: 1, text: text)
    }

    private func assertInlineBannerLayout<Banner: View, Content: View>(
        banner: (String) -> Banner,
        content: (String) -> Content,
        wrappingText: String,
        shortText: String
    ) {
        precondition(wrappingText.count > shortText.count, "wrapping text must be the longer one")
        let standard = fittedSize(of: banner(wrappingText), at: .large)
        #expect(standard.width <= Self.narrow.width)
        #expect(standard.height >= Palette.Spacing.touchTarget)
        assertCloseButtonInline(
            bannerHeight: standard.height,
            contentHeight: fittedSize(of: content(wrappingText), at: .large).height)
        for size in Self.accessibilitySizes {
            let wrapped = fittedSize(of: banner(wrappingText), at: size)
            #expect(wrapped.width <= Self.narrow.width)
            #expect(wrapped.height > standard.height)
            let short = fittedSize(of: banner(shortText), at: size)
            #expect(short.width <= Self.narrow.width)
            assertCloseButtonInline(
                bannerHeight: short.height,
                contentHeight: fittedSize(of: content(shortText), at: size).height)
        }
    }

    private func assertCloseButtonInline(bannerHeight: CGFloat, contentHeight: CGFloat) {
        precondition(contentHeight > 0, "content height must be positive")
        #expect(bannerHeight >= contentHeight)
        #expect(bannerHeight < contentHeight + Palette.Spacing.touchTarget)
    }

    private func fittedSize<Content: View>(
        of content: Content,
        at typeSize: DynamicTypeSize
    ) -> CGSize {
        UIHostingController(rootView: content.dynamicTypeSize(typeSize))
            .sizeThatFits(in: Self.narrow)
    }
}
