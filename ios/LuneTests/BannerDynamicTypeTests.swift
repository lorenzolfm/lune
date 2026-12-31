import LunePhone
import SwiftUI
import Testing
import UIKit

@testable import Lune

@MainActor
struct BannerDynamicTypeTests {
    @Test func errorBannerKeepsCloseButtonInlineAndFitsAtAccessibilityDynamicType() {
        let text = "Could not connect to the terminal because the daemon rejected the request"
        let notice = ErrorNotice(text).font(.caption).fixedSize(horizontal: false, vertical: true)
        assertInlineBannerLayout(banner: ErrorBanner(text, dismiss: {}), content: notice)
    }

    @Test func launchWarningRowKeepsCloseButtonInlineAndFitsAtAccessibilityDynamicType() {
        let warning = LaunchWarning(
            machine: "mac", pid: 42, number: 1,
            text: "MCP server startup failed because the configured binary could not be executed")
        let content = VStack(alignment: .leading, spacing: Palette.Spacing.rowStack) {
            MachineChip(name: warning.machine).font(Palette.Typography.metadata)
            Label(warning.text, systemImage: "exclamationmark.triangle")
                .font(Palette.Typography.rowSubtitle)
                .fixedSize(horizontal: false, vertical: true)
        }
        assertInlineBannerLayout(
            banner: LaunchWarningRow(warning: warning, onDismiss: {}), content: content)
    }

    private func assertInlineBannerLayout<Banner: View, Content: View>(
        banner: Banner, content: Content
    ) {
        let narrow = CGSize(width: 320, height: CGFloat.greatestFiniteMagnitude)
        let standard = fittedSize(of: banner, at: .large, in: narrow)
        let contentStandard = fittedSize(of: content, at: .large, in: narrow)
        #expect(standard.width <= narrow.width)
        #expect(standard.height >= Palette.Spacing.touchTarget)
        #expect(standard.height < contentStandard.height + Palette.Spacing.touchTarget)
        for size in [DynamicTypeSize.accessibility1, .accessibility5] {
            let accessible = fittedSize(of: banner, at: size, in: narrow)
            #expect(accessible.width <= narrow.width)
            #expect(accessible.height > standard.height)
        }
    }

    private func fittedSize<Content: View>(
        of content: Content,
        at typeSize: DynamicTypeSize,
        in bounds: CGSize
    ) -> CGSize {
        precondition(bounds.width > 0, "bounds width must be positive")
        precondition(bounds.height > 0, "bounds height must be positive")
        return UIHostingController(rootView: content.dynamicTypeSize(typeSize))
            .sizeThatFits(in: bounds)
    }
}
