import Foundation
import LunePhone
import SwiftUI
import Testing
import UIKit

@testable import Lune

@Suite(.serialized)
@MainActor
struct AdaptiveRowHeaderDynamicTypeTests {
    private static let narrow = CGSize(width: 320, height: CGFloat.greatestFiniteMagnitude)
    private static let layoutTolerance: CGFloat = 1
    private static let longMachine = "build-workstation-for-ios-integration-tests.example.com"
    private static let standardSizes: [DynamicTypeSize] = [.large, .xxxLarge]
    private static let accessibilitySizes: [DynamicTypeSize] = [.accessibility1, .accessibility5]
    private static let longTitle =
        "Investigate intermittent timeout when syncing worktree status across connected machines"

    @Test func adaptiveRowHeaderKeepsTimestampInlineBelowAccessibilitySizes() async throws {
        let timestamp = "5 min"
        let trailing = Text(timestamp).font(Palette.Typography.metadata)
        let header = AdaptiveRowHeader {
            Text(Self.longTitle).font(Palette.Typography.rowTitle)
        } trailing: {
            trailing
        }

        for size in Self.standardSizes + Self.accessibilitySizes {
            let frames = try await rowFrames(
                header, at: size, title: Self.longTitle, trailing: timestamp)
            let natural = fittedSize(of: trailing, at: size)
            #expect(abs(frames.trailing.width - natural.width) <= Self.layoutTolerance)
            #expect(abs(frames.trailing.height - natural.height) <= Self.layoutTolerance)
            if size.isAccessibilitySize {
                let gap = frames.trailing.minY - frames.title.maxY
                #expect(abs(gap - Palette.Spacing.rowStack) <= Self.layoutTolerance)
            } else {
                let gap = frames.trailing.minX - frames.title.maxX
                #expect(gap >= Palette.Spacing.inline - Self.layoutTolerance)
            }
        }
    }

    @Test func adaptiveRowHeaderExpandsTitleWhenTrailingIsEmpty() {
        let showTrailing = false
        let header = AdaptiveRowHeader(alignment: .center) {
            Color.clear.aspectRatio(1, contentMode: .fit)
        } trailing: {
            if showTrailing {
                Text("5 min").font(Palette.Typography.metadata)
            }
        }

        for size in Self.standardSizes {
            let headerSize = fittedSize(of: header, at: size)
            #expect(headerSize.width == Self.narrow.width)
            #expect(headerSize.height == Self.narrow.width)
        }
    }

    @Test func longMachineNameLeavesRoomForProjectTitle() async throws {
        let title = "Continuous integration tools"
        let header = AdaptiveRowHeader(trailingWidth: .flexible) {
            Text(title)
        } trailing: {
            MachineChip(name: Self.longMachine)
                .accessibilityLabel(Self.longMachine)
        }

        try await assertSharedWidth(header, title: title)
    }

    @Test func longMachineNameLeavesRoomForAgentStatus() async throws {
        let status = "Waiting for permission to run integration tests"
        let agent = sampleAgent(
            machine: Self.longMachine, placed: nil,
            status: .waiting(why: .permission, message: status))
        let header = AgentStatusHeader(agent: agent, machine: agent.machine)

        try await assertSharedWidth(header, title: status)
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

    @Test func worktreeHeaderKeepsActionsInlineBelowAccessibilitySizes() async throws {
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
        try await assertTouchTargetTrailingLayout(
            header, title: worktree.name,
            trailing: WorktreeHeader.menuAccessibilityLabel(for: worktree.name))
    }

    @Test func inboxFilterBannerKeepsShowAllInlineBelowAccessibilitySizes() async throws {
        let presentation = InboxActiveFilterBannerPresentation(
            machine: "workstation-with-a-long-name",
            hiddenAttentionCount: 3
        )
        let banner = InboxActiveFilterBanner(presentation: presentation, clearFilter: {})
        try await assertTouchTargetTrailingLayout(
            banner, title: presentation.statusAccessibilityLabel, trailing: "Show all")
    }

    private func assertSharedWidth<Header: View>(_ header: Header, title: String) async throws {
        let minimumWidth = (Self.narrow.width - Palette.Spacing.inline) / 3
        for size in Self.standardSizes {
            let frames = try await rowFrames(
                header, at: size, title: title, trailing: Self.longMachine)
            #expect(frames.title.width >= minimumWidth)
            #expect(frames.trailing.width >= minimumWidth)
        }
    }

    private func assertTouchTargetTrailingLayout<Header: View>(
        _ header: Header, title: String, trailing: String
    ) async throws {
        for size in Self.standardSizes + Self.accessibilitySizes {
            let frames = try await rowFrames(header, at: size, title: title, trailing: trailing)
            #expect(frames.trailing.width >= Palette.Spacing.touchTarget)
            #expect(frames.trailing.height >= Palette.Spacing.touchTarget)
        }
    }

    private func rowFrames<Header: View>(
        _ header: Header, at size: DynamicTypeSize, title: String, trailing: String
    ) async throws -> (title: CGRect, trailing: CGRect) {
        let fitted = fittedSize(of: header, at: size)
        #expect(fitted.width <= Self.narrow.width)
        #expect(fitted.height > 0)
        let nodes = try await MountedAccessibility.nodes(
            header
                .fixedSize(horizontal: false, vertical: true)
                .frame(width: Self.narrow.width)
                .dynamicTypeSize(size)
                .environment(\.layoutDirection, .leftToRight)
        )
        let titleFrame = try #require(nodes.first { $0.accessibilityLabel == title })
            .accessibilityFrame
        let trailingFrame = try #require(nodes.first { $0.accessibilityLabel == trailing })
            .accessibilityFrame
        if size.isAccessibilitySize {
            #expect(titleFrame.maxY <= trailingFrame.minY)
        } else {
            #expect(titleFrame.maxX <= trailingFrame.minX)
            #expect(titleFrame.minY < trailingFrame.maxY)
            #expect(trailingFrame.minY < titleFrame.maxY)
        }
        return (titleFrame, trailingFrame)
    }

    private func fittedSize<Content: View>(
        of content: Content,
        at typeSize: DynamicTypeSize
    ) -> CGSize {
        UIHostingController(rootView: content.dynamicTypeSize(typeSize))
            .sizeThatFits(in: Self.narrow)
    }
}
