// Watch ↔ iPhone message contract. Foundation-only so the logic tests can
// compile it without WatchConnectivity, a watch destination, or the app
// target. Both the iOS relay and the watch app speak this JSON.
//
// The relay is separate from direct Watch voice. A dictated note that
// arrives while the phone is unreachable is
// queued on the watch and sent on reconnect — never dropped.

import Foundation

enum WatchOp: String, Codable, Sendable {
    case ping
    case chat
    case listProjects
    case resolveProject
    case saveNote
}

struct WatchRequest: Codable, Equatable, Sendable {
    var op: WatchOp
    var id: String
    var text: String?
    var projectId: String?
    var device: UUID? = nil
}

/// The phone's non-secret pairing UUID travels with a queued clip. It is
/// never an authorization token. Missing or malformed pins require local
/// recovery on the phone, including pre-upgrade inbox files.
struct WatchClip: Equatable, Sendable {
    let id: String
    let kind: String
    let device: UUID?

    init(id: String, kind: String, device: UUID?) {
        self.id = UUID(uuidString: id)?.uuidString ?? UUID().uuidString
        self.kind = kind == "chat" ? "chat" : "note"
        self.device = device
    }

    var filename: String { "\(id)~\(kind)~\(device?.uuidString ?? "local").wav" }

    init?(file: URL) {
        guard file.pathExtension == "wav" else { return nil }
        let parts = file.deletingPathExtension().lastPathComponent.split(separator: "~", omittingEmptySubsequences: false)
        guard parts.count >= 2 else { return nil }
        let kind = String(parts[1])
        let valid = parts.count == 3 && UUID(uuidString: String(parts[0])) != nil &&
            (kind == "chat" || kind == "note")
        self.init(id: String(parts[0]), kind: kind,
                  device: valid ? UUID(uuidString: String(parts[2])) : nil)
    }

    func matches(_ current: UUID?) -> Bool { device != nil && device == current }

    /// Bind a failed chat recording to its original route across phone
    /// restarts. A second transcription must never reinterpret a Home
    /// request as a regular model turn, or vice versa.
    static func reserveRoute(for wav: URL, home: Bool) throws -> Bool {
        let marker = routeMarker(for: wav)
        let route = Data((home ? "home" : "chat").utf8)
        do {
            try route.write(to: marker, options: .withoutOverwriting)
            return true
        } catch {
            return try Data(contentsOf: marker) == route
        }
    }

    static func routeMarker(for wav: URL) -> URL {
        wav.deletingPathExtension().appendingPathExtension("route")
    }
}

/// A pre-existing chat reservation means the phone may have gone away
/// anywhere between choosing the session and receiving the HTTP response.
/// Only the hub's acceptance allows us to retire that audio without review.
enum WatchChatHandoff {
    enum Recovery: Equatable { case process, review, complete }

    private static func ledger(for wav: URL) -> URL {
        wav.deletingLastPathComponent().appendingPathComponent("chat-receipts.json")
    }

    private static func receipts(for wav: URL) throws -> [String] {
        do {
            return try JSONDecoder().decode([String].self, from: Data(contentsOf: ledger(for: wav)))
        } catch let error as CocoaError where error.code == .fileReadNoSuchFile {
            return []
        }
    }

    static func recovery(for wav: URL) -> Recovery {
        guard let clip = WatchClip(file: wav), clip.kind == "chat" else { return .process }
        guard clip.device != nil else { return .review }
        do {
            if try receipts(for: wav).contains(clip.filename) { return .complete }
            let route = try Data(contentsOf: WatchClip.routeMarker(for: wav))
            // Home has its own stable submission id and can retry safely.
            return route == Data("home".utf8) ? .process : .review
        } catch let error as CocoaError where error.code == .fileReadNoSuchFile {
            return .process
        } catch {
            return .review
        }
    }

    /// Called serially by the main-actor relay, before waiting for another
    /// reply frame. Only opaque clip and device IDs go into the inbox ledger.
    /// If it cannot be written, leave the route reservation in place.
    @discardableResult
    static func recordCompletion(for wav: URL) -> Bool {
        guard let clip = WatchClip(file: wav), clip.kind == "chat", clip.device != nil else { return false }
        do {
            var recent = try receipts(for: wav)
            if recent.contains(clip.filename) { return true }
            recent.append(clip.filename)
            try JSONEncoder().encode(Array(recent.suffix(128))).write(to: ledger(for: wav), options: .atomic)
            return true
        } catch {
            return false
        }
    }
}

/// A timeout releases the UI but leaves this ID eligible for a late final
/// answer. Starting another question, completing or resetting supersedes it.
struct WatchChatTurn {
    private static let key = "watchRelay.pendingChat.v1"
    private let defaults: UserDefaults
    private(set) var id: String?

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        id = defaults.string(forKey: Self.key)
    }

    mutating func begin(_ id: String) {
        self.id = id
        defaults.set(id, forKey: Self.key)
    }

    func matches(_ candidate: String) -> Bool {
        !candidate.isEmpty && id == candidate
    }

    mutating func clear() {
        id = nil
        defaults.removeObject(forKey: Self.key)
    }
}

struct WatchProject: Codable, Equatable, Sendable {
    var id: String
    var name: String
    var slug: String
}

struct WatchResponse: Codable, Equatable, Sendable {
    var id: String
    var ok: Bool
    var op: String
    var text: String?
    var agentName: String?
    var paired: Bool?
    var reachable: Bool?
    var thinking: Bool?
    var done: Bool?
    var projects: [WatchProject]?
    var error: String?
    var device: UUID? = nil

    static func ack(_ id: String, op: String) -> WatchResponse {
        WatchResponse(id: id, ok: true, op: op, text: nil, agentName: nil,
                      paired: nil, reachable: nil, thinking: nil, done: nil,
                      projects: nil, error: nil)
    }

    static func fail(_ id: String, op: String, _ message: String) -> WatchResponse {
        WatchResponse(id: id, ok: false, op: op, text: nil, agentName: nil,
                      paired: nil, reachable: nil, thinking: nil, done: nil,
                      projects: nil, error: message)
    }
}

/// Inline markdown (bold, italics, code, links) for chat text, newlines kept.
/// Falls back to the plain string if the parser rejects it.
func markdownAttributed(_ text: String) -> AttributedString {
    let options = AttributedString.MarkdownParsingOptions(
        interpretedSyntax: .inlineOnlyPreservingWhitespace)
    return (try? AttributedString(markdown: text, options: options)) ?? AttributedString(text)
}

enum ProjectMatch: Equatable, Sendable {
    case none
    case one(WatchProject)
    case many([WatchProject])
}

/// Fuzzy project picker for "all via dictation" on the watch. Strips filler
/// ("the", "project") and matches name or slug, exact first then contains.
enum ProjectMatcher {
    private static let stop: Set<String> = ["the", "a", "an", "my", "project", "to", "for"]

    static func match(spoken: String, among projects: [WatchProject]) -> ProjectMatch {
        let needle = normalize(spoken)
        guard !needle.isEmpty else { return .none }

        let exact = projects.filter {
            normalize($0.name) == needle || normalize($0.slug) == needle
        }
        if exact.count == 1 { return .one(exact[0]) }
        if exact.count > 1 { return .many(exact) }

        let contained = projects.filter {
            let name = normalize($0.name)
            let slug = normalize($0.slug)
            return name.contains(needle) || needle.contains(name) || slug.contains(needle)
        }
        if contained.count == 1 { return .one(contained[0]) }
        if contained.count > 1 { return .many(contained) }
        return .none
    }

    static func normalize(_ raw: String) -> String {
        let tokens = raw.lowercased()
            .split { !$0.isLetter && !$0.isNumber }
            .map(String.init)
            .filter { !stop.contains($0) }
        return tokens.joined(separator: " ")
    }
}

/// Hands-free endpoint for watch dictation. Pure so WatchBridgeTests can drive
/// it without a microphone. Chat uses the tight window; notes use the patient
/// one so a mid-thought pause does not cut the recording.
struct WatchEndpoint: Equatable, Sendable {
    /// Trailing silence that completes the turn, once some speech was heard.
    var silence: TimeInterval
    /// Ignore trailing silence until this much voiced time has landed, so a
    /// breath before the first word does not send an empty clip.
    var minSpeech: TimeInterval
    /// Hard cap. Chat is short; notes may run to two minutes.
    var maxDuration: TimeInterval

    /// A one-word chat answer can finish below minSpeech. Notes keep the full threshold.
    var shortSpeechSilence: TimeInterval? = nil

    static let chat = WatchEndpoint(silence: 1.1, minSpeech: 0.35, maxDuration: 45, shortSpeechSilence: 2)
    static let note = WatchEndpoint(silence: 1.8, minSpeech: 0.45, maxDuration: 120)

    func shouldStop(heardSpeech: Bool, spokenFor: TimeInterval, silentFor: TimeInterval,
                    elapsed: TimeInterval) -> Bool {
        if elapsed >= maxDuration { return true }
        guard heardSpeech else { return false }
        if spokenFor >= minSpeech { return silentFor >= silence }
        guard let shortSpeechSilence else { return false }
        return silentFor >= shortSpeechSilence
    }
}

/// Older hubs sent speaker_rejected without a reason. Never assume a mismatch.
func voiceRejectionNotice(reason: String?) -> String {
    switch reason {
    case "mismatch": "Your voice didn’t match. Please try again."
    case "unavailable": "Voice verification is unavailable. Try again shortly."
    default: "I couldn’t verify your voice. Please try again."
    }
}

/// Listening can resume immediately after a text-only answer. Retain the
/// exchange until new speech or server text actually arrives.
struct WatchTurnText: Equatable, Sendable {
    private(set) var transcript = ""
    private(set) var reply = ""
    private var waitingForSpeech = false
    private var finalReply = false

    mutating func beginListening() {
        waitingForSpeech = true
    }

    /// Discard words from an unfinished take. Silence after an answer
    /// leaves the last completed exchange on screen.
    mutating func discardPartial() {
        if !waitingForSpeech { self = WatchTurnText() }
        waitingForSpeech = false
    }

    mutating func heardSpeech() {
        guard waitingForSpeech else { return }
        self = WatchTurnText()
    }

    mutating func receiveTranscript(_ text: String) {
        guard !text.isEmpty else { return }
        heardSpeech()
        transcript = text
    }

    mutating func receiveReply(_ text: String, final: Bool) {
        guard !text.isEmpty else { return }
        heardSpeech()
        if final {
            reply = text
            finalReply = true
        } else if !finalReply {
            reply = reply.isEmpty ? text : reply + " " + text
        }
    }
}
