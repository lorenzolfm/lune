import SwiftUI

struct ScrollFollow: Equatable {
    private let turnID: AskTurn.ID?
    private let stepCount: Int
    private let stopped: TurnStop?
    private let waiting: Bool

    init(lastTurn: AskTurn?, waiting: Bool) {
        turnID = lastTurn?.id
        stepCount = lastTurn?.steps.count ?? 0
        stopped = lastTurn?.stopped
        self.waiting = waiting
    }

    var hasTurn: Bool { turnID != nil }

    func shouldScroll(from previous: Self, awayFromEnd: Bool) -> Bool {
        guard turnID != nil else { return false }
        if turnID != previous.turnID { return true }
        return !awayFromEnd && self != previous
    }
}

enum TranscriptScroll {
    static let endID = "end"
    static let awayThreshold: CGFloat = 100

    static func initialAnchor(isTalk: Bool, hasTurns: Bool) -> UnitPoint {
        isTalk && !hasTurns ? .top : .bottom
    }

    static func isAwayFromEnd(contentHeight: CGFloat, visibleMaxY: CGFloat) -> Bool {
        contentHeight - visibleMaxY > awayThreshold
    }

    static func showsJumpButton(awayFromEnd: Bool, hasTurns: Bool) -> Bool {
        awayFromEnd && hasTurns
    }
}

struct TranscriptEndAnchor: View {
    var body: some View {
        Color.clear
            .frame(height: 1)
            .id(TranscriptScroll.endID)
            .accessibilityHidden(true)
    }
}

struct TranscriptListEndAnchor: View {
    var body: some View {
        TranscriptEndAnchor()
            .listRowBackground(Color.clear)
            .listRowSeparator(.hidden)
            .listRowInsets(EdgeInsets())
    }
}

struct LatestMessageButton: View {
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
    let initialAnchor: UnitPoint
    @Binding var awayFromEnd: Bool

    func body(content: Content) -> some View {
        ScrollViewReader { reader in
            content
                .defaultScrollAnchor(initialAnchor, for: .initialOffset)
                .scrollDismissesKeyboard(.interactively)
                .onChange(of: follow) { old, new in
                    if new.shouldScroll(from: old, awayFromEnd: awayFromEnd) {
                        reader.scrollTo(TranscriptScroll.endID, anchor: .bottom)
                    }
                }
                .onScrollGeometryChange(for: Bool.self) { geometry in
                    TranscriptScroll.isAwayFromEnd(
                        contentHeight: geometry.contentSize.height,
                        visibleMaxY: geometry.visibleRect.maxY
                    )
                } action: { _, far in
                    awayFromEnd = far
                }
                .overlay(alignment: .bottom) {
                    if TranscriptScroll.showsJumpButton(
                        awayFromEnd: awayFromEnd, hasTurns: follow.hasTurn
                    ) {
                        LatestMessageButton {
                            withAnimation {
                                reader.scrollTo(TranscriptScroll.endID, anchor: .bottom)
                            }
                        }
                    }
                }
        }
    }
}

extension View {
    func transcriptScroll(
        follow: ScrollFollow,
        initialAnchor: UnitPoint = .bottom,
        awayFromEnd: Binding<Bool>
    ) -> some View {
        modifier(
            TranscriptScrollModifier(
                follow: follow,
                initialAnchor: initialAnchor,
                awayFromEnd: awayFromEnd
            )
        )
    }
}
