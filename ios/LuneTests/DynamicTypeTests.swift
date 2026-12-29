import LunePhone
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

    @Test func dictationStatusStripRejectsIdleAndMapsActiveStates() {
        #expect(DictationStatusStrip.Activity(.idle) == nil)
        #expect(DictationStatusStrip.Activity(.starting) == .starting)
        #expect(DictationStatusStrip.Activity(.listening) == .listening)
        #expect(DictationStatusStrip.Activity(.finishing) == .finishing)
    }

    @Test func dictationListeningDotScalesWithDynamicType() {
        let bounds = CGSize(width: 320, height: CGFloat.greatestFiniteMagnitude)
        let standardHost = UIHostingController(
            rootView: DictationListeningDot().dynamicTypeSize(.large))
        let accessibilityHost = UIHostingController(
            rootView: DictationListeningDot().dynamicTypeSize(.accessibility5))

        let standardSize = standardHost.sizeThatFits(in: bounds)
        let accessibilitySize = accessibilityHost.sizeThatFits(in: bounds)

        #expect(standardSize.width > 0)
        #expect(standardSize.height > 0)
        #expect(accessibilitySize.width > standardSize.width)
        #expect(accessibilitySize.height > standardSize.height)
    }

    @Test func agentScreenWrapToggleMeetsMinimumTouchTarget() {
        let bounds = CGSize(width: 320, height: CGFloat.greatestFiniteMagnitude)
        let sizes: [DynamicTypeSize] = [.xSmall, .large, .accessibility5]

        for isWrapped in [false, true] {
            for typeSize in sizes {
                let host = UIHostingController(
                    rootView: AgentScreenWrapToggle(isWrapped: .constant(isWrapped))
                        .dynamicTypeSize(typeSize))
                let fitted = host.sizeThatFits(in: bounds)
                #expect(fitted.width >= Palette.Spacing.touchTarget)
                #expect(fitted.height >= Palette.Spacing.touchTarget)
            }
        }
    }

    @Test func terminalRetryButtonMeetsMinimumTouchTarget() {
        let bounds = CGSize(width: 320, height: CGFloat.greatestFiniteMagnitude)
        let sizes: [DynamicTypeSize] = [.xSmall, .large, .accessibility5]

        for typeSize in sizes {
            let host = UIHostingController(
                rootView: TerminalRetryButton(retry: {})
                    .dynamicTypeSize(typeSize))
            let fitted = host.sizeThatFits(in: bounds)
            #expect(fitted.width >= Palette.Spacing.touchTarget)
            #expect(fitted.height >= Palette.Spacing.touchTarget)
        }
    }

    @Test func agentScreenWrapToggleDistinguishesStatesWithoutColorOnly() {
        let unwrapped = AgentScreenWrapToggle.Presentation(isWrapped: false)
        let wrapped = AgentScreenWrapToggle.Presentation(isWrapped: true)

        #expect(unwrapped == .unwrapped)
        #expect(wrapped == .wrapped)
        #expect(unwrapped != wrapped)
        #expect(unwrapped.symbolName == nil)
        #expect(unwrapped.fontWeight == .regular)
        #expect(unwrapped.foregroundStyle == Palette.accent)
        #expect(unwrapped.backgroundStyle == .clear)
        #expect(!unwrapped.hasSelectedBorder)
        #expect(wrapped.symbolName == "checkmark")
        #expect(wrapped.fontWeight == .semibold)
        #expect(wrapped.foregroundStyle == Palette.ink)
        #expect(wrapped.backgroundStyle == Palette.accent)
        #expect(wrapped.hasSelectedBorder)
    }

    @Test func worktreeHeaderReflowsAtAccessibilityDynamicType() {
        let worktree = sampleWorktree(id: 1, name: "feature-adaptive-header")
        let narrowBounds = CGSize(width: 320, height: CGFloat.greatestFiniteMagnitude)
        let wideBounds = CGSize(width: 1000, height: CGFloat.greatestFiniteMagnitude)
        let idleHeader = WorktreeHeader(
            worktree: worktree,
            ask: {},
            busy: nil,
            reached: true,
            performFlow: { _ in },
            close: {})
        let busyHeader = WorktreeHeader(
            worktree: worktree,
            ask: {},
            busy: .updatingFlow,
            reached: true,
            performFlow: { _ in },
            close: {})

        let standardHost = UIHostingController(rootView: busyHeader.dynamicTypeSize(.large))
        let accessibilityHost = UIHostingController(
            rootView: busyHeader.dynamicTypeSize(.accessibility5))
        let wideStandardIdleHost = UIHostingController(
            rootView: idleHeader.dynamicTypeSize(.large))
        let wideStandardBusyHost = UIHostingController(
            rootView: busyHeader.dynamicTypeSize(.large))
        let wideAccessibilityIdleHost = UIHostingController(
            rootView: idleHeader.dynamicTypeSize(.accessibility5))
        let wideAccessibilityBusyHost = UIHostingController(
            rootView: busyHeader.dynamicTypeSize(.accessibility5))

        let standardSize = standardHost.sizeThatFits(in: narrowBounds)
        let accessibilitySize = accessibilityHost.sizeThatFits(in: narrowBounds)
        let wideStandardIdleSize = wideStandardIdleHost.sizeThatFits(in: wideBounds)
        let wideStandardBusySize = wideStandardBusyHost.sizeThatFits(in: wideBounds)
        let wideAccessibilityIdleSize = wideAccessibilityIdleHost.sizeThatFits(in: wideBounds)
        let wideAccessibilityBusySize = wideAccessibilityBusyHost.sizeThatFits(in: wideBounds)

        #expect(standardSize.width <= narrowBounds.width)
        #expect(standardSize.height > 0)
        #expect(accessibilitySize.width <= narrowBounds.width)
        #expect(accessibilitySize.height > standardSize.height)
        #expect(wideStandardBusySize.height == wideStandardIdleSize.height)
        #expect(wideAccessibilityBusySize.height > wideAccessibilityIdleSize.height)
    }

    private func sampleRunningFlowEntry(worktree: UInt64, name: String) -> FlowEntry {
        let running = Flow(
            harness: .claudeCode,
            harnessNext: nil,
            flowName: "pr",
            title: nil,
            progress: "1/3",
            activeView: nil,
            since: nil,
            badge: "running",
            state: .running,
            detail: nil,
            awaitingIdle: nil,
            limitResetsAt: nil,
            controls: [],
            interactive: false,
            overnight: false,
            pendingLandHold: nil,
            landHoldEditable: false,
            upNext: nil,
            startAfter: nil,
            landAfter: nil)
        return FlowEntry(
            machine: "mac",
            project: ProjectTag(id: 1, name: "lune", colour: .blue),
            worktree: worktree,
            worktreeName: name,
            flow: running,
            terminal: nil)
    }

    @Test func landAfterFlowOptionsReflowsAtAccessibilityDynamicType() {
        let entry = sampleRunningFlowEntry(worktree: 1, name: "feature-adaptive-land-after")
        let narrowBounds = CGSize(width: 320, height: CGFloat.greatestFiniteMagnitude)
        let wideBounds = CGSize(width: 1000, height: CGFloat.greatestFiniteMagnitude)
        let unselectedOptions = VStack {
            LandAfterFlowOptions(flows: [entry], after: .constant(.typed("")))
        }
        let selectedOptions = VStack {
            LandAfterFlowOptions(flows: [entry], after: .constant(.flow(worktree: 1)))
        }

        let standardHost = UIHostingController(rootView: selectedOptions.dynamicTypeSize(.large))
        let accessibilityHost = UIHostingController(
            rootView: selectedOptions.dynamicTypeSize(.accessibility5))
        let wideStandardUnselectedHost = UIHostingController(
            rootView: unselectedOptions.dynamicTypeSize(.large))
        let wideStandardSelectedHost = UIHostingController(
            rootView: selectedOptions.dynamicTypeSize(.large))
        let wideAccessibilityUnselectedHost = UIHostingController(
            rootView: unselectedOptions.dynamicTypeSize(.accessibility5))
        let wideAccessibilitySelectedHost = UIHostingController(
            rootView: selectedOptions.dynamicTypeSize(.accessibility5))

        let standardSize = standardHost.sizeThatFits(in: narrowBounds)
        let accessibilitySize = accessibilityHost.sizeThatFits(in: narrowBounds)
        let wideStandardUnselectedSize = wideStandardUnselectedHost.sizeThatFits(in: wideBounds)
        let wideStandardSelectedSize = wideStandardSelectedHost.sizeThatFits(in: wideBounds)
        let wideAccessibilityUnselectedSize = wideAccessibilityUnselectedHost.sizeThatFits(
            in: wideBounds)
        let wideAccessibilitySelectedSize = wideAccessibilitySelectedHost.sizeThatFits(
            in: wideBounds)

        #expect(standardSize.width <= narrowBounds.width)
        #expect(standardSize.height > 0)
        #expect(accessibilitySize.width <= narrowBounds.width)
        #expect(accessibilitySize.height > standardSize.height)
        #expect(wideStandardSelectedSize.height == wideStandardUnselectedSize.height)
        #expect(wideAccessibilitySelectedSize.height > wideAccessibilityUnselectedSize.height)
    }
}
