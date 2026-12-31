struct InboxWaitingEmptyState: Equatable {
    let title: String
    let systemImage: String
    let description: String

    init(only: String?, hasAwayMachines: Bool) {
        if let only {
            precondition(!only.isEmpty, "filtered machine must not be empty")
        }
        if hasAwayMachines {
            title = "Waiting status incomplete"
            systemImage = "wifi.exclamationmark"
            if let only {
                description = "Waiting agents on \(only) will appear here when it reconnects."
            } else {
                description = "Waiting agents will appear here when machines reconnect."
            }
        } else {
            title = "No agents waiting"
            systemImage = "tray"
            if let only {
                description = "No agents on \(only) are waiting for a reply."
            } else {
                description = "Agents that need a reply will appear here."
            }
        }
    }
}
