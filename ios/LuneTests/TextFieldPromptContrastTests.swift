import Foundation
import SwiftUI
import Testing
import UIKit

@testable import Lune

@MainActor
struct TextFieldPromptContrastTests {
    private static let channelTolerance = 1e-4

    private struct ResolvedRGBA {
        let red: Double
        let green: Double
        let blue: Double
        let alpha: Double
    }

    private static let appearances: [(UIUserInterfaceStyle, UIAccessibilityContrast)] = [
        (.light, .normal),
        (.light, .high),
        (.dark, .normal),
        (.dark, .high),
    ]

    @Test func surfacePromptUsesPaletteMuteAndMeetsContrastAcrossThemes() throws {
        #expect(TextFieldPromptGround.surface.backgroundColor == Palette.surface)
        #expect(TextFieldPromptGround.surface.promptColor == Palette.mute)

        for (style, contrast) in Self.appearances {
            let traits = makeTraits(style: style, contrast: contrast)
            let ratio = try contrastRatio(
                foreground: TextFieldPromptGround.surface.promptColor,
                background: TextFieldPromptGround.surface.backgroundColor,
                traits: traits)
            let minimumRatio = contrast == .high ? 7.0 : 4.5
            #expect(ratio >= minimumRatio)
        }
    }

    @Test func liftedPromptMeetsContrastAcrossThemesAndStaysDistinctFromText() throws {
        #expect(TextFieldPromptGround.lifted.backgroundColor == Palette.lifted)

        for (style, contrast) in Self.appearances {
            let traits = makeTraits(style: style, contrast: contrast)
            let ratio = try contrastRatio(
                foreground: TextFieldPromptGround.lifted.promptColor,
                background: TextFieldPromptGround.lifted.backgroundColor,
                traits: traits)
            let minimumRatio = contrast == .high ? 7.0 : 4.5
            #expect(ratio >= minimumRatio)

            let resolvedPrompt = try resolvedRGBA(
                UIColor(TextFieldPromptGround.lifted.promptColor).resolvedColor(with: traits))
            let resolvedMute = try resolvedRGBA(
                UIColor(Palette.mute).resolvedColor(with: traits))

            if style == .dark && contrast == .normal {
                let resolvedText = try resolvedRGBA(
                    UIColor(Palette.text).resolvedColor(with: traits))
                #expect(
                    abs(
                        resolvedPrompt.red
                            - (resolvedMute.red + (resolvedText.red - resolvedMute.red) * 0.25))
                        <= Self.channelTolerance)
                #expect(
                    abs(
                        resolvedPrompt.green
                            - (resolvedMute.green
                                + (resolvedText.green - resolvedMute.green) * 0.25))
                        <= Self.channelTolerance)
                #expect(
                    abs(
                        resolvedPrompt.blue
                            - (resolvedMute.blue + (resolvedText.blue - resolvedMute.blue) * 0.25))
                        <= Self.channelTolerance)
                #expect(abs(resolvedPrompt.alpha - 1) <= Self.channelTolerance)

                let textSeparation = try contrastRatio(
                    foreground: Palette.textOnLifted,
                    background: TextFieldPromptGround.lifted.promptColor,
                    traits: traits)
                #expect(textSeparation >= 1.5)
            } else {
                #expect(abs(resolvedPrompt.red - resolvedMute.red) <= Self.channelTolerance)
                #expect(abs(resolvedPrompt.green - resolvedMute.green) <= Self.channelTolerance)
                #expect(abs(resolvedPrompt.blue - resolvedMute.blue) <= Self.channelTolerance)
                #expect(abs(resolvedPrompt.alpha - resolvedMute.alpha) <= Self.channelTolerance)
            }
        }
    }

    @Test func unspecifiedTraitsFallBackToDarkStandardLiftedBlend() throws {
        let unspecifiedTraits = makeTraits(style: .unspecified, contrast: .unspecified)
        let darkTraits = makeTraits(style: .dark, contrast: .normal)
        let unspecifiedPrompt = try resolvedRGBA(
            UIColor(TextFieldPromptGround.lifted.promptColor).resolvedColor(with: unspecifiedTraits)
        )
        let darkPrompt = try resolvedRGBA(
            UIColor(TextFieldPromptGround.lifted.promptColor).resolvedColor(with: darkTraits))
        #expect(abs(unspecifiedPrompt.red - darkPrompt.red) <= Self.channelTolerance)
        #expect(abs(unspecifiedPrompt.green - darkPrompt.green) <= Self.channelTolerance)
        #expect(abs(unspecifiedPrompt.blue - darkPrompt.blue) <= Self.channelTolerance)
        #expect(abs(unspecifiedPrompt.alpha - darkPrompt.alpha) <= Self.channelTolerance)

        let ratio = try contrastRatio(
            foreground: TextFieldPromptGround.lifted.promptColor,
            background: TextFieldPromptGround.lifted.backgroundColor,
            traits: unspecifiedTraits)
        #expect(ratio >= 4.5)
    }

    @Test func textFieldComponentsBindExpectedPromptGroundsAndRenderPrompts() {
        #expect(AskComposer.promptGround == .lifted)
        #expect(AskComposer.promptGround.backgroundColor == Palette.lifted)
        #expect(NewAgentPromptRow<Int>.promptGround == .surface)
        #expect(NewAgentPromptRow<Int>.promptGround.backgroundColor == Palette.surface)

        let surfaceField = PromptedTextField(
            "Branch name", text: .constant(""), prompt: "fix-the-thing")
        #expect(surfaceField.ground == .surface)

        let labelFallbackField = PromptedTextField("Branch name", text: .constant(""))
        #expect(labelFallbackField.ground == .surface)
        #expect(labelFallbackField.prompt == nil)

        let liftedField = PromptedTextField(
            "Reply", text: .constant(""), prompt: "Ask", ground: .lifted)
        #expect(liftedField.ground == .lifted)

        for field in [surfaceField, labelFallbackField, liftedField] {
            let host = UIHostingController(rootView: field)
            let size = host.sizeThatFits(
                in: CGSize(width: 320, height: CGFloat.greatestFiniteMagnitude))
            #expect(size.width > 0)
            #expect(size.height > 0)
        }
    }

    @Test func emptyStyledPromptsFitAtAccessibilityDynamicType() {
        let composerHost = UIHostingController(
            rootView: EmptyPromptAskComposer()
                .frame(width: 320)
                .dynamicTypeSize(.accessibility5))
        let composerSize = composerHost.sizeThatFits(
            in: CGSize(width: 320, height: CGFloat.greatestFiniteMagnitude))
        #expect(composerSize.width <= 320)
        #expect(composerSize.height > 0)

        let rowHost = UIHostingController(
            rootView: EmptyPromptNewAgentRow()
                .frame(width: 320)
                .dynamicTypeSize(.accessibility5))
        let rowSize = rowHost.sizeThatFits(
            in: CGSize(width: 320, height: CGFloat.greatestFiniteMagnitude))
        #expect(rowSize.width <= 320)
        #expect(rowSize.height > 0)
    }

    private func makeTraits(
        style: UIUserInterfaceStyle,
        contrast: UIAccessibilityContrast
    ) -> UITraitCollection {
        UITraitCollection { mutableTraits in
            mutableTraits.userInterfaceStyle = style
            mutableTraits.accessibilityContrast = contrast
        }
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
        try #require((0...1).contains(red))
        try #require((0...1).contains(green))
        try #require((0...1).contains(blue))
        try #require((0...1).contains(alpha))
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
}

private struct EmptyPromptAskComposer: View {
    @State private var outbox = Outbox()
    @State private var dictation = VoiceDictation()
    @FocusState private var typing: Bool

    var body: some View {
        AskComposer(
            outbox: outbox,
            dictation: dictation,
            prompt: "Ask a longer multiline question on dark lifted ground",
            access: .full,
            typing: $typing,
            send: {},
            toggleDictation: {}
        )
        .environment(AnnouncementBus(deliver: { _ in }))
    }
}

private struct EmptyPromptNewAgentRow: View {
    @State private var outbox = Outbox()
    @State private var dictation = VoiceDictation()
    @FocusState private var focusedField: Int?

    var body: some View {
        NewAgentPromptRow(
            prompt: "Message Claude with a longer multiline placeholder",
            outbox: outbox,
            dictation: dictation,
            canDictate: true,
            focusedField: $focusedField,
            field: 0,
            startDictation: {}
        )
    }
}
