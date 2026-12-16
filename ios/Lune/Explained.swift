import Foundation
import LunePhone

extension Explained {
    init(_ summary: String) {
        self.init(summary: summary, detail: nil)
    }

    init(_ error: Error) {
        switch error {
        case Unanswered.Refused(let why), Unanswered.InDoubt(let why):
            self = why
        default:
            self.init(error.localizedDescription)
        }
    }
}

func reason(_ error: Error) -> String {
    Explained(error).summary
}
