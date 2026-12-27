import LunePhone
import SwiftUI

extension MachineReachability {
    static func listingRetry(
        reached: Reached, directReach: Reached?, retrying: Bool
    ) -> RetryStatus {
        if retrying { return .retrying }
        switch reached {
        case .reached: return .ready
        case .reaching: return .blocked
        case .unreached:
            return canReconnect(reached, directReach: directReach) ? .ready : .blocked
        }
    }
}

struct ListingRetryNotice: View {
    let why: String
    let machine: Machine
    let spoken: Spoken
    @Environment(Luned.self) private var luned
    @Environment(AnnouncementBus.self) private var announcements
    @State private var retrying = false
    @State private var sensory = SensoryCue()

    var body: some View {
        ErrorNotice(
            why,
            retry: {
                retrying = true
                sensory.fire(.impact(weight: .light))
            },
            retryStatus: MachineReachability.listingRetry(
                reached: machine.reached,
                directReach: luned.directReach(via: machine.at.via),
                retrying: retrying)
        )
        .sensoryCue(sensory)
        .task(id: retrying) {
            guard retrying else { return }
            let pending = announcements.post(spoken, settles: AnnouncementBus.busySettle)
            await luned.refreshHost(via: machine.at.via)
            announcements.cancel(pending)
            retrying = false
        }
    }
}
