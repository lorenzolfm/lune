import Foundation
import LunePhone
import SwiftUI
import Testing
import UIKit

@testable import Lune

@MainActor
struct NewAgentAccessibilityTests {
    private static let waitsMax = 200

    private struct ResolvedRGBA {
        let red: Double
        let green: Double
        let blue: Double
        let alpha: Double
    }

    @Test func permissionNoticeRejectsBlankTextAndUsesAccessiblePaletteMuteContrast() throws {
        #expect(NewAgentPermissionNotice("") == nil)
        #expect(NewAgentPermissionNotice("  \n\t ") == nil)
        #expect(NewAgentPermissionNotice.foregroundColor == Palette.mute)

        let appearances: [(UIUserInterfaceStyle, UIAccessibilityContrast)] = [
            (.light, .normal),
            (.light, .high),
            (.dark, .normal),
            (.dark, .high),
        ]
        for (style, contrast) in appearances {
            let traits = UITraitCollection { mutableTraits in
                mutableTraits.userInterfaceStyle = style
                mutableTraits.accessibilityContrast = contrast
            }
            let ratio = try contrastRatio(
                foreground: NewAgentPermissionNotice.foregroundColor,
                background: Palette.surface,
                traits: traits)
            let minimumRatio = contrast == .high ? 7.0 : 4.5
            #expect(ratio >= minimumRatio)
        }

        let notice = try #require(permissionNotice(harness: .pi, mode: .supervised))
        let noticeView = try #require(NewAgentPermissionNotice("  \(notice)  "))
        #expect(noticeView.notice == notice)
        let host = UIHostingController(rootView: noticeView)
        let size = host.sizeThatFits(
            in: CGSize(width: 320, height: CGFloat.greatestFiniteMagnitude))
        #expect(size.width > 0)
        #expect(size.height > 0)
    }

    @Test func startingButtonLabelHidesDecorativeProgressViewFromVoiceOver() async throws {
        let scene = try #require(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(
            rootView: NewAgentStartButtonLabel(isLocked: true))
        window.isHidden = false
        defer { window.isHidden = true }

        for _ in 0..<Self.waitsMax where accessibilityNodes(in: window).isEmpty {
            try await Task.sleep(for: .milliseconds(10))
        }

        let nodes = accessibilityNodes(in: window)
        try #require(!nodes.isEmpty)
        #expect(nodes.count == 1)
        #expect(nodes.compactMap(\.accessibilityLabel) == ["Starting…"])
    }

    private func contrastRatio(
        foreground: Color,
        background: Color,
        traits: UITraitCollection
    ) throws -> Double {
        let foregroundRGBA = try resolvedRGBA(UIColor(foreground).resolvedColor(with: traits))
        let backgroundRGBA = try resolvedRGBA(UIColor(background).resolvedColor(with: traits))
        try #require((0...1).contains(foregroundRGBA.alpha))
        try #require(backgroundRGBA.alpha == 1)
        let composited = ResolvedRGBA(
            red: foregroundRGBA.red * foregroundRGBA.alpha
                + backgroundRGBA.red * (1 - foregroundRGBA.alpha),
            green: foregroundRGBA.green * foregroundRGBA.alpha
                + backgroundRGBA.green * (1 - foregroundRGBA.alpha),
            blue: foregroundRGBA.blue * foregroundRGBA.alpha
                + backgroundRGBA.blue * (1 - foregroundRGBA.alpha),
            alpha: 1)
        let foregroundLuminance = relativeLuminance(composited)
        let backgroundLuminance = relativeLuminance(backgroundRGBA)
        let lighter = max(foregroundLuminance, backgroundLuminance)
        let darker = min(foregroundLuminance, backgroundLuminance)
        return (lighter + 0.05) / (darker + 0.05)
    }

    private func resolvedRGBA(_ color: UIColor) throws -> ResolvedRGBA {
        var red: CGFloat = 0
        var green: CGFloat = 0
        var blue: CGFloat = 0
        var alpha: CGFloat = 0
        try #require(color.getRed(&red, green: &green, blue: &blue, alpha: &alpha))
        return ResolvedRGBA(
            red: Double(red), green: Double(green), blue: Double(blue), alpha: Double(alpha))
    }

    private func relativeLuminance(_ color: ResolvedRGBA) -> Double {
        let channel: (Double) -> Double = { value in
            value <= 0.04045 ? value / 12.92 : pow((value + 0.055) / 1.055, 2.4)
        }
        return 0.2126 * channel(color.red) + 0.7152 * channel(color.green)
            + 0.0722 * channel(color.blue)
    }

    private func accessibilityNodes(in root: Any) -> [NSObject] {
        guard let object = root as? NSObject else { return [] }
        var nodes = object.isAccessibilityElement ? [object] : []
        if let children = object.accessibilityElements, !children.isEmpty {
            nodes.append(contentsOf: children.flatMap(accessibilityNodes))
        } else if let view = object as? UIView {
            nodes.append(contentsOf: view.subviews.flatMap(accessibilityNodes))
        }
        return nodes
    }
}
