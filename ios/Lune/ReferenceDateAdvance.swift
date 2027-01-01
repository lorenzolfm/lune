import Combine
import Foundation
import SwiftUI

extension View {
    func advancesReferenceDate(_ referenceDate: Binding<Date>, at deadline: Date?) -> some View {
        modifier(ReferenceDateAdvance(referenceDate: referenceDate, deadline: deadline))
    }
}

private struct ReferenceDateAdvance: ViewModifier {
    private struct Wakeup: Equatable {
        let referenceDate: Date
        let deadline: Date
    }

    @Binding var referenceDate: Date
    let deadline: Date?
    @Environment(\.scenePhase) private var scenePhase

    func body(content: Content) -> some View {
        let wakeup = deadline.map { Wakeup(referenceDate: referenceDate, deadline: $0) }
        content
            .task(id: wakeup) {
                guard let wakeup else { return }
                let delay = wakeup.deadline.timeIntervalSinceNow
                if delay > 0 {
                    do {
                        try await Task.sleep(for: .seconds(delay))
                    } catch {
                        return
                    }
                }
                guard !Task.isCancelled else { return }
                referenceDate = Date()
            }
            .onChange(of: scenePhase) { _, phase in
                if phase == .active {
                    referenceDate = Date()
                }
            }
            .onReceive(NotificationCenter.default.publisher(for: .NSSystemClockDidChange)) { _ in
                referenceDate = Date()
            }
    }
}
