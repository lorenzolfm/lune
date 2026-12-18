import Observation
import SwiftUI

struct SensoryCue: Equatable {
    private var count: UInt64 = 0
    private(set) var feedback: SensoryFeedback?

    init() {}

    mutating func fire(_ feedback: SensoryFeedback) {
        count &+= 1
        self.feedback = feedback
    }
}

@Observable
final class SensoryBus {
    private(set) var cue = SensoryCue()

    func fire(_ feedback: SensoryFeedback) {
        cue.fire(feedback)
    }
}

struct SensoryBusHost: View {
    let bus: SensoryBus

    var body: some View {
        Color.clear
            .allowsHitTesting(false)
            .accessibilityHidden(true)
            .sensoryCue(bus.cue)
    }
}

extension View {
    func sensoryCue(_ cue: SensoryCue) -> some View {
        sensoryFeedback(trigger: cue) { _, now in
            now.feedback
        }
    }
}
