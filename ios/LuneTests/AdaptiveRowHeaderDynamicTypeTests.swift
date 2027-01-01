import Foundation
import LunePhone
import SwiftUI
import Testing
import UIKit

@testable import Lune

@MainActor
struct AdaptiveRowHeaderDynamicTypeTests {
    private static let narrow = CGSize(width: 320, height: CGFloat.greatestFiniteMagnitude)
    private static let standardSizes: [DynamicTypeSize] = [.large, .xxxLarge]
    private static let accessibilitySizes: [DynamicTypeSize] = [.accessibility1, .accessibility5]
    private static let longTitle =
        "Investigate intermittent timeout when syncing worktree status across connected machines"

    @Test func adaptiveRowHeaderKeepsTrailingInlineBelowAccessibilitySizes() {
        let title = Text(Self.longTitle).font(Palette.Typography.rowTitle)
        let trailing = Color.clear.frame(width: 44, height: 60)
        let header = AdaptiveRowHeader(alignment: .center) {
            title
        } trailing: {
            trailing
        }
        let stacked = VStack(alignment: .leading, spacing: Palette.Spacing.rowStack) {
            title
            trailing
        }
        .frame(maxWidth: .infinity, alignment: .leading)

        for size in Self.standardSizes {
            let headerSize = fittedSize(of: header, at: size)
            let stackedSize = fittedSize(of: stacked, at: size)
            #expect(headerSize.width <= Self.narrow.width)
            #expect(headerSize.height > 0)
            #expect(headerSize.height < stackedSize.height)
        }

        for size in Self.accessibilitySizes {
            let headerSize = fittedSize(of: header, at: size)
            let stackedSize = fittedSize(of: stacked, at: size)
            #expect(headerSize.width <= Self.narrow.width)
            #expect(headerSize.height == stackedSize.height)
        }
    }

    @Test func adaptiveRowHeaderExpandsTitleWhenTrailingIsEmpty() {
        let showTrailing = false
        let header = AdaptiveRowHeader {
            Text(Self.longTitle).font(Palette.Typography.rowTitle)
        } trailing: {
            if showTrailing {
                Text("5 min").font(Palette.Typography.metadata)
            }
        }
        let bareTitle = Text(Self.longTitle)
            .font(Palette.Typography.rowTitle)
            .frame(maxWidth: .infinity, alignment: .leading)

        for size in Self.standardSizes {
            let headerSize = fittedSize(of: header, at: size)
            let bareSize = fittedSize(of: bareTitle, at: size)
            #expect(headerSize.width <= Self.narrow.width)
            #expect(headerSize.height == bareSize.height)
        }
    }

    @Test func agentRowFitsNarrowWidthAndReflowsAtAccessibilityDynamicType() {
        let withTimestamp = AgentRow(
            agent: sampleAgent(name: Self.longTitle, since: Date(timeIntervalSince1970: 100)),
            showProject: true,
            askPlace: nil,
            onOpenTerminal: { _ in },
            onAsk: { _ in }
        )
        let withoutTimestamp = AgentRow(
            agent: sampleAgent(name: Self.longTitle, since: nil),
            showProject: true,
            askPlace: nil,
            onOpenTerminal: { _ in },
            onAsk: { _ in }
        )

        let largeSize = fittedSize(of: withTimestamp, at: .large)
        for size in Self.standardSizes {
            let fitted = fittedSize(of: withTimestamp, at: size)
            #expect(fitted.width <= Self.narrow.width)
            #expect(fitted.height > 0)
        }

        for size in Self.accessibilitySizes {
            let fitted = fittedSize(of: withTimestamp, at: size)
            let fittedWithoutTimestamp = fittedSize(of: withoutTimestamp, at: size)
            #expect(fitted.width <= Self.narrow.width)
            #expect(fitted.height > fittedWithoutTimestamp.height)
            #expect(fitted.height > largeSize.height)
        }
    }

    @Test func worktreeHeaderWithLongNameKeepsActionsInlineBelowAccessibilitySizes() {
        let worktree = sampleWorktree(
            id: 1,
            name: "feature-keep-adaptive-row-header-inline-layout"
        )
        let header = WorktreeHeader(
            worktree: worktree,
            ask: {},
            busy: nil,
            reached: true,
            performFlow: { _ in },
            close: {}
        )
        let titleOnly = Text(worktree.name)
            .font(Palette.Typography.rowTitle)
            .textCase(nil)

        assertTouchTargetTrailingLayout(header: header, titleOnly: titleOnly)
    }

    @Test func inboxActiveFilterBannerWithLongMachineKeepsShowAllInlineBelowAccessibilitySizes() {
        let presentation = InboxActiveFilterBannerPresentation(
            machine: "workstation-with-a-long-name",
            hiddenAttentionCount: 3
        )
        let banner = InboxActiveFilterBanner(presentation: presentation, clearFilter: {})
        let titleOnly = VStack(alignment: .leading, spacing: Palette.Spacing.detailStack) {
            AdaptiveStack(alignment: .center, spacing: Palette.Spacing.inline) {
                Label("Filtered to", systemImage: "line.3.horizontal.decrease.circle.fill")
                    .font(Palette.Typography.metadata)
                MachineChip(name: presentation.machine)
            }
            if let hiddenSummary = presentation.hiddenSummary {
                Text(hiddenSummary)
                    .font(Palette.Typography.rowSubtitle)
                    .monospacedDigit()
                    .fixedSize(horizontal: false, vertical: true)
            }
        }

        assertTouchTargetTrailingLayout(header: banner, titleOnly: titleOnly)
    }

    private func assertTouchTargetTrailingLayout<Header: View, Title: View>(
        header: Header,
        titleOnly: Title
    ) {
        let largeSize = fittedSize(of: header, at: .large)
        for size in Self.standardSizes {
            let fitted = fittedSize(of: header, at: size)
            let titleHeight = fittedSize(of: titleOnly, at: size).height
            let minStacked = titleHeight + Palette.Spacing.rowStack + Palette.Spacing.touchTarget
            #expect(fitted.width <= Self.narrow.width)
            #expect(fitted.height >= Palette.Spacing.touchTarget)
            #expect(fitted.height < minStacked)
        }

        for size in Self.accessibilitySizes {
            let fitted = fittedSize(of: header, at: size)
            let titleHeight = fittedSize(of: titleOnly, at: size).height
            let minStacked = titleHeight + Palette.Spacing.rowStack + Palette.Spacing.touchTarget
            #expect(fitted.width <= Self.narrow.width)
            #expect(fitted.height >= minStacked)
            #expect(fitted.height > largeSize.height)
        }
    }

    private func fittedSize<Content: View>(
        of content: Content,
        at typeSize: DynamicTypeSize
    ) -> CGSize {
        UIHostingController(rootView: content.dynamicTypeSize(typeSize))
            .sizeThatFits(in: Self.narrow)
    }
}
