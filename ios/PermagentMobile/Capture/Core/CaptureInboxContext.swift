// Words for the Capture inbox when the phone is not paired to a Mac.
//
// Captures are saved on the phone whether or not it is paired, so the inbox
// must be reachable without pairing, and must say plainly where the captures
// are: on this iPhone, not (yet) on a Mac. Pure so the wording is tested.

import Foundation

enum CaptureInboxContext {
    /// The label above the list when the inbox is opened from the unpaired state.
    static let unpairedBanner = "On this iPhone, not yet on your Mac"

    /// The entry on the pairing screen, with the count when there is one.
    static func unpairedEntryTitle(count: Int) -> String {
        count > 0 ? "\(count) capture\(count == 1 ? "" : "s") on this iPhone" : "Captures on this iPhone"
    }
}
