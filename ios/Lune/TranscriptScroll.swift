import SwiftUI

struct ScrollFollow: Equatable {
    private let turnID: AskTurn.ID?
    private let stepCount: Int
    private let stopped: TurnStop?
    private let waiting: Bool

    init(lastTurn: AskTurn?, waiting: Bool) {
        turnID = lastTurn?.id
        stepCount = lastTurn?.renderedSteps.count ?? 0
        stopped = lastTurn?.stopped
        self.waiting = waiting
    }

    var hasTurn: Bool { turnID != nil }

    func initialAnchor(isTalk: Bool) -> UnitPoint {
        isTalk && !hasTurn ? .top : .bottom
    }

    func showsJumpButton(awayFromEnd: Bool) -> Bool {
        hasTurn && awayFromEnd
    }

    func shouldScroll(from previous: Self, awayFromEnd: Bool) -> Bool {
        guard hasTurn else { return false }
        if turnID != previous.turnID { return true }
        return !awayFromEnd && self != previous
    }
}

enum TranscriptScroll {
    fileprivate static let endID = "end"
    private static let awayThreshold: CGFloat = 100

    static var endAnchor: some View {
        Color.clear
            .frame(height: 1)
            .accessibilityHidden(true)
            .id(endID)
    }

    static func isAwayFromEnd(_ geometry: ScrollGeometry) -> Bool {
        let insets = geometry.contentInsets
        let height = geometry.containerSize.height - insets.top - insets.bottom
        guard height > 0 else { return false }
        let top = max(0, geometry.contentOffset.y + insets.top)
        return geometry.contentSize.height - (top + height) > awayThreshold
    }
}

private struct LatestMessageButton: View {
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Label("Latest message", systemImage: "arrow.down")
                .labelStyle(.iconOnly)
                .touchTarget()
                .background(.regularMaterial, in: Circle())
        }
        .padding(.bottom, 6)
    }
}

private struct TranscriptScrollModifier: ViewModifier {
    let follow: ScrollFollow
    let isTalk: Bool
    @State private var awayFromEnd = false

    func body(content: Content) -> some View {
        ScrollViewReader { reader in
            content
                .defaultScrollAnchor(follow.initialAnchor(isTalk: isTalk), for: .initialOffset)
                .scrollDismissesKeyboard(.interactively)
                .onChange(of: follow) { old, new in
                    if new.shouldScroll(from: old, awayFromEnd: awayFromEnd) {
                        reader.scrollTo(TranscriptScroll.endID, anchor: .bottom)
                    }
                }
                .onScrollGeometryChange(for: Bool.self) { geometry in
                    TranscriptScroll.isAwayFromEnd(geometry)
                } action: { _, far in
                    awayFromEnd = far
                }
                .overlay(alignment: .bottom) {
                    if follow.showsJumpButton(awayFromEnd: awayFromEnd) {
                        LatestMessageButton {
                            reader.scrollTo(TranscriptScroll.endID, anchor: .bottom)
                        }
                    }
                }
        }
    }
}

extension View {
    func transcriptScroll(follow: ScrollFollow, isTalk: Bool = false) -> some View {
        modifier(TranscriptScrollModifier(follow: follow, isTalk: isTalk))
    }
}
