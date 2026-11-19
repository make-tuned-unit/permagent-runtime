// Core.swift — the pure logic of permagent-audiocap (helper protocol v2).
//
// Nothing in this file opens an audio device, asks for a permission or writes
// a recording, so `--self-test` (SelfTest.swift) can exercise all of it:
// argument parsing, the level mapping, 100 ms frame slicing, meeting-time
// arithmetic, the decisions about when a run of audio ends and how much
// silence stands in for the missing time, the retry ladders, the stdout
// backlog policy, the JSON lines, the downmix, and which processes a tap may
// include or must leave out.

import AVFoundation
import Foundation

// MARK: wire constants

enum Wire {
    static let protocolVersion = 2
    /// Present in the binary so a shell can tell a v2 helper from the v1 one before it speaks to it.
    static let protocolMarker = "PERMAGENT_AUDIOCAP_PROTOCOL_V2"
    /// Unchanged from v1: `system_audio.rs` scans the binary for this before it passes `--include-bundle-id`.
    static let scopedSourceMarker = "PERMAGENT_AUDIOCAP_SCOPED_SOURCE_V1"
    static let pcmRate: Double = 16_000
    /// One `pcm` frame: 100 ms at 16 kHz.
    static let frameSamples = 1_600
    static let levelFloorDb: Double = -60
}

// MARK: arguments

enum Sides: String, Equatable {
    case mic, system, both

    var hasMic: Bool { self != .system }
    var hasSystem: Bool { self != .mic }
    var tracks: [String] {
        switch self {
        case .mic: return ["me"]
        case .system: return ["them"]
        case .both: return ["me", "them"]
        }
    }
}

enum Mode: Equatable {
    case record, selfTest, version, listSourceScope, probeSystemAudio
}

struct ArgsError: Error, Equatable {
    let message: String
}

struct Args: Equatable {
    var mode: Mode = .record
    var outDir: String?
    var parentPID: Int32?
    var sides: Sides = .both
    /// nil is Auto: the Mac's default input, followed as it changes.
    var micDevice: String?
    var excludeBundleID: String?
    var includeBundleID: String?
    var part = 0
    var startMs: Int64 = 0

    /// Flags of the ScreenCaptureKit helper. Refused by name so an old shell that starts this
    /// helper gets a visible error instead of a recording it cannot read.
    static let v1Flags: Set<String> = [
        "--chunk-seconds", "--pcm-diagnostics", "--preflight-only", "--require-existing-permission",
    ]

    /// Strict on purpose. v1 ignored what it did not know, which is how a mixed-version pair
    /// could turn "record this one app" into "record everything".
    static func parse(_ argv: [String]) -> Result<Args, ArgsError> {
        func fail(_ message: String) -> Result<Args, ArgsError> { .failure(ArgsError(message: message)) }
        var args = Args()
        var seen = Set<String>()
        var modes = 0
        var startGiven = false
        var index = 0
        while index < argv.count {
            let flag = argv[index]
            index += 1
            if v1Flags.contains(flag) {
                return fail("\(flag) belongs to helper protocol v1; this helper speaks protocol v2")
            }
            guard seen.insert(flag).inserted else { return fail("\(flag) was given twice") }
            switch flag {
            case "--self-test":
                args.mode = .selfTest
                modes += 1
            case "--version":
                args.mode = .version
                modes += 1
            case "--list-source-scope":
                args.mode = .listSourceScope
                modes += 1
            case "--probe-system-audio":
                args.mode = .probeSystemAudio
                modes += 1
            case "--out", "--parent-pid", "--sides", "--mic-device", "--exclude-bundle-id",
                 "--include-bundle-id", "--part", "--start-ms":
                guard index < argv.count, !argv[index].isEmpty, !argv[index].hasPrefix("--") else {
                    return fail("\(flag) needs a value")
                }
                let value = argv[index]
                index += 1
                switch flag {
                case "--out":
                    args.outDir = value
                case "--parent-pid":
                    guard let pid = Int32(value), pid > 0 else { return fail("--parent-pid must be a process id") }
                    args.parentPID = pid
                case "--sides":
                    guard let sides = Sides(rawValue: value) else { return fail("--sides must be mic, system or both") }
                    args.sides = sides
                case "--mic-device":
                    args.micDevice = value == "auto" ? nil : value
                case "--exclude-bundle-id":
                    args.excludeBundleID = value
                case "--include-bundle-id":
                    args.includeBundleID = value
                case "--part":
                    guard let part = Int(value), (0...9_999).contains(part) else {
                        return fail("--part must be a whole number from 0 to 9999")
                    }
                    args.part = part
                case "--start-ms":
                    guard let ms = Int64(value), ms >= 0 else { return fail("--start-ms must be a whole number of milliseconds") }
                    args.startMs = ms
                    startGiven = true
                default:
                    break
                }
            default:
                return fail("unknown argument \(flag)")
            }
        }
        guard modes <= 1 else {
            return fail("only one of --self-test, --version, --list-source-scope and --probe-system-audio may be given")
        }
        if let include = args.includeBundleID, include == args.excludeBundleID {
            return fail("--include-bundle-id must name an application other than the excluded one")
        }
        switch args.mode {
        case .selfTest, .version, .probeSystemAudio:
            break
        case .listSourceScope:
            guard args.includeBundleID != nil else { return fail("--list-source-scope requires --include-bundle-id") }
        case .record:
            guard args.outDir != nil else { return fail("--out is required") }
            if args.part == 0 {
                guard args.startMs == 0 else { return fail("--start-ms needs --part 1 or higher: part 0 starts the meeting at 0") }
            } else {
                guard startGiven else { return fail("--part \(args.part) needs --start-ms") }
            }
        }
        return .success(args)
    }
}

// MARK: commands on stdin

enum Command: Equatable {
    case pause, resume, stop
    /// nil is Auto.
    case mic(uid: String?)

    /// One line from the shell. nil for anything that is not a command (it is ignored, never echoed).
    static func parse(_ line: String) -> Command? {
        let text = line.trimmingCharacters(in: .whitespacesAndNewlines)
        switch text {
        case "pause": return .pause
        case "resume": return .resume
        case "stop": return .stop
        default: break
        }
        guard text.hasPrefix("mic ") else { return nil }
        let value = String(text.dropFirst(4)).trimmingCharacters(in: .whitespaces)
        guard !value.isEmpty else { return nil }
        return .mic(uid: value == "auto" ? nil : value)
    }
}

// MARK: level

enum Level {
    /// −60 dB..0 dB of RMS mapped linearly onto 0..1.
    static func fromRMS(_ rms: Double) -> Double {
        guard rms.isFinite, rms > 0 else { return 0 }
        let db = 20 * log10(rms)
        return min(1, max(0, (db - Wire.levelFloorDb) / -Wire.levelFloorDb))
    }
}

/// What came in since the last `level` line.
struct LevelWindow {
    private(set) var sumSquares: Double = 0
    private(set) var count = 0

    mutating func add(_ samples: [Float]) {
        for sample in samples { sumSquares += Double(sample) * Double(sample) }
        count += samples.count
    }

    mutating func clear() {
        sumSquares = 0
        count = 0
    }

    /// nil when nothing arrived in the window (which is not the same as silence arriving).
    mutating func take() -> Double? {
        defer { clear() }
        guard count > 0 else { return nil }
        return Level.fromRMS((sumSquares / Double(count)).squareRoot())
    }
}

/// The microphone delivers about one buffer per level tick, so now and then a tick falls
/// between two buffers. The last value is shown for that one tick instead of a flicker to 0;
/// a second empty tick in a row reads 0.
struct LevelHold {
    private var last: Double = 0
    private var holding = false

    mutating func next(_ window: Double?) -> Double {
        if let value = window {
            last = value
            holding = false
            return value
        }
        if !holding {
            holding = true
            return last
        }
        last = 0
        return 0
    }

    mutating func reset() {
        last = 0
        holding = false
    }
}

// MARK: 100 ms frames

/// Cuts a stream of 16 kHz samples into frames of exactly `frameSamples`.
struct FrameSlicer {
    let frameSamples: Int
    private(set) var pending: [Float] = []

    init(frameSamples: Int) {
        self.frameSamples = max(1, frameSamples)
    }

    mutating func push(_ samples: [Float]) -> [[Float]] {
        pending.append(contentsOf: samples)
        var frames: [[Float]] = []
        while pending.count >= frameSamples {
            frames.append(Array(pending[0..<frameSamples]))
            pending.removeFirst(frameSamples)
        }
        return frames
    }

    /// The unfinished frame, filled up with silence, when a run of audio ends. nil when nothing is waiting.
    mutating func flush() -> [Float]? {
        guard !pending.isEmpty else { return nil }
        var frame = pending
        frame.append(contentsOf: [Float](repeating: 0, count: frameSamples - pending.count))
        pending.removeAll(keepingCapacity: true)
        return frame
    }
}

// MARK: the meeting clock

/// One clock for both tracks. Part time is milliseconds since this helper said `ready`;
/// meeting time is part time plus `--start-ms`. Device timestamps (mach host time) and
/// "now" are read on the same scale, so a buffer's place in the meeting does not depend
/// on when a queue got round to it.
struct MeetingClock {
    let originHost: UInt64
    let startOffsetMs: Int64
    let nanosPerTick: Double

    init(originHost: UInt64, startOffsetMs: Int64, numer: UInt32, denom: UInt32) {
        self.originHost = originHost
        self.startOffsetMs = startOffsetMs
        self.nanosPerTick = Double(numer) / Double(max(denom, 1))
    }

    func partMs(host: UInt64) -> Double {
        let ticks = host >= originHost ? Double(host - originHost) : -Double(originHost - host)
        return ticks * nanosPerTick / 1_000_000
    }

    func meetingMs(partMs: Double) -> Int64 {
        startOffsetMs + Int64(partMs.rounded())
    }

    /// Host ticks as nanoseconds, in whole numbers and without overflowing on the way.
    static func nanos(ticks: UInt64, numer: UInt32, denom: UInt32) -> UInt64 {
        let d = UInt64(max(denom, 1))
        let n = UInt64(numer)
        return (ticks / d) * n + (ticks % d) * n / d
    }
}

/// Meeting time is awake time: the host clock behind it stops while the Mac sleeps. This
/// compares it with the clock that keeps counting, so a sleep in the middle of a recording
/// is reported (`warn gap`, detail `sleep`) with how long it lasted.
struct SleepWatch {
    static let thresholdMs: Double = 1_000
    private var lastAsleepMs: Double?

    /// Both clocks in ms since boot. Returns the ms slept since the previous call, when it was at least a second.
    mutating func check(awakeMs: Double, continuousMs: Double) -> Double? {
        let asleepMs = continuousMs - awakeMs
        defer { lastAsleepMs = asleepMs }
        guard let last = lastAsleepMs else { return nil }
        let slept = asleepMs - last
        return slept >= SleepWatch.thresholdMs ? slept : nil
    }
}

enum HostStamp {
    /// A device's own timestamp for the first sample of a buffer, when it is believable;
    /// otherwise the time the buffer arrived minus its length. A stamp from the future, or
    /// one more than two seconds stale on arrival, would move a whole track, so it is not trusted.
    static func sanitize(stampMs: Double?, arrivalMs: Double, durationMs: Double) -> Double {
        let fallback = arrivalMs - durationMs
        guard let stamp = stampMs, stamp.isFinite else { return fallback }
        if stamp > arrivalMs + 5 || stamp < fallback - 2_000 { return fallback }
        return stamp
    }
}

// MARK: runs, gaps and padding

/// A run is audio that arrived without a break at one sample rate. Inside a run, time is
/// counted in samples; a new run takes its start from the meeting clock again, and the
/// time in between is written to the file as silence.
struct RunTimeline {
    /// A delivery more than this late (by host time) ends the run.
    static let gapMs: Double = 250

    enum Cause: String, Equatable {
        case start
        case resume
        case rateChange = "rate-change"
        case deliveryGap = "delivery-gap"
        /// Small losses that added up: the run's sample count has fallen this far behind the clock.
        case lag
    }

    private(set) var baseMs: Double?
    private(set) var rate: Double = 0
    private(set) var frames: Int64 = 0
    private(set) var lastEndMs: Double?
    private var everRan = false

    var hasRun: Bool { baseMs != nil }

    /// Part time the run has reached, counted in samples.
    var expectedMs: Double? {
        guard let base = baseMs, rate > 0 else { return nil }
        return base + Double(frames) / rate * 1000
    }

    /// Why the buffer heard at `heardMs` cannot continue the current run; nil when it can.
    func cause(heardMs: Double, rate newRate: Double) -> Cause? {
        guard let expected = expectedMs else { return everRan ? .resume : .start }
        if newRate != rate { return .rateChange }
        if let last = lastEndMs, heardMs - last > RunTimeline.gapMs { return .deliveryGap }
        if heardMs - expected > RunTimeline.gapMs { return .lag }
        return nil
    }

    /// Starts a run. `floorMs` is how far the file and the pcm stream have already been
    /// written: a timeline never steps backwards. Returns the run's base, in part time.
    mutating func begin(heardMs: Double, rate newRate: Double, floorMs: Double) -> Double {
        let base = max(0, heardMs, floorMs)
        baseMs = base
        rate = newRate
        frames = 0
        lastEndMs = nil
        everRan = true
        return base
    }

    mutating func advance(heardMs: Double, frames count: Int) {
        guard rate > 0 else { return }
        frames += Int64(count)
        lastEndMs = heardMs + Double(count) / rate * 1000
    }

    /// Pause, resume or a rebuilt device: the next buffer starts a new run.
    mutating func invalidate() {
        baseMs = nil
        lastEndMs = nil
        frames = 0
    }
}

// MARK: retry ladders

enum RetryLadder {
    /// A microphone that would not start: 1, 2, 4 s, then every 5 s for the whole meeting.
    static func micDelay(failures: Int) -> Double {
        min(5, pow(2, Double(max(1, failures) - 1)))
    }

    /// A tap that could not be built: 2 s, 5 s, then every 15 s (it also retries on device changes).
    static func tapDelay(failures: Int) -> Double {
        failures <= 1 ? 2 : (failures == 2 ? 5 : 15)
    }
}

// MARK: mislabelled sample rates

/// Counts the samples a source really delivers per second of host time. A Bluetooth headset
/// in hands-free mode can deliver 16 kHz audio through a format that still says 48 kHz, and
/// audio written under the wrong label plays at the wrong speed. The label is only overruled
/// when the measurement is far from it, sits on a standard rate, and does so twice in a row.
struct RateEstimator {
    static let standardRates: [Double] = [
        8_000, 11_025, 12_000, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000, 88_200, 96_000, 176_400, 192_000,
    ]
    static let windowMs: Double = 1_500
    /// A label within 15% of the measurement is believed (lost buffers lower the measurement).
    static let tolerance = 0.15
    /// A measurement must sit within 4% of a standard rate to be adopted.
    static let snap = 0.04
    static let confirmations = 2

    private var windowStartMs: Double?
    private var windowFrames: Int64 = 0
    private var lastEndMs: Double?
    private var candidate: Double = 0
    private var agreeing = 0

    mutating func reset() {
        windowStartMs = nil
        windowFrames = 0
        lastEndMs = nil
        candidate = 0
        agreeing = 0
    }

    static func nearestStandard(_ measured: Double) -> Double? {
        guard measured.isFinite, measured > 0 else { return nil }
        var best: Double?
        var bestError = snap
        for rate in standardRates {
            let error = abs(measured / rate - 1)
            if error <= bestError {
                best = rate
                bestError = error
            }
        }
        return best
    }

    /// Feed every delivery in order. Returns the rate to use instead of `labelled` once the evidence is in.
    mutating func observe(heardMs: Double, frames: Int, labelled: Double) -> Double? {
        guard labelled > 0, frames > 0 else { return nil }
        // a break in delivery ends the window: the missing time would read as a low rate
        if let last = lastEndMs, heardMs - last > RunTimeline.gapMs {
            windowStartMs = nil
            windowFrames = 0
        }
        lastEndMs = heardMs + Double(frames) / labelled * 1000
        guard let start = windowStartMs else {
            windowStartMs = heardMs
            windowFrames = Int64(frames)
            return nil
        }
        let spanMs = heardMs - start
        guard spanMs >= RateEstimator.windowMs else {
            windowFrames += Int64(frames)
            return nil
        }
        // the samples delivered before this buffer, over the time between the two buffers' first samples
        let measured = Double(windowFrames) / (spanMs / 1000)
        windowStartMs = heardMs
        windowFrames = Int64(frames)
        if abs(measured / labelled - 1) <= RateEstimator.tolerance {
            candidate = 0
            agreeing = 0
            return nil
        }
        guard let standard = RateEstimator.nearestStandard(measured), standard != labelled else {
            candidate = 0
            agreeing = 0
            return nil
        }
        if standard == candidate {
            agreeing += 1
        } else {
            candidate = standard
            agreeing = 1
        }
        guard agreeing >= RateEstimator.confirmations else { return nil }
        candidate = 0
        agreeing = 0
        return standard
    }
}

// MARK: system audio that stays silent

/// There is no public call that says whether "System Audio Recording" was allowed: a tap
/// that was refused still starts and delivers zeros. This is the public-API substitute, and
/// it is a hint, not a verdict. The condition: the tap has never delivered a non-zero
/// sample, and for ten seconds running some process it listens to has been playing. An app
/// that holds its output open on true digital silence (a call nobody is speaking in) looks
/// exactly the same, so the steps are careful:
///   1. the first time, only rebuild the tap (one made before the person answered the
///      permission prompt may stay silent after they allow it);
///   2. if the new tap is silent for another ten seconds, say so (`silent-so-far`);
///   3. after that, rebuild every 30 s for as long as nothing has been heard and something plays.
struct SilenceWatch {
    static let thresholdMs: Double = 10_000
    static let rebuildEveryMs: Double = 30_000

    enum Action: Equatable {
        case none
        /// Build the tap again, quietly.
        case rebuild
        /// Raise the soft hint.
        case warn
    }

    private enum Stage {
        case watching, rebuiltOnce, warned
    }

    private(set) var playingSinceMs: Double?
    private var stage = Stage.watching
    private var lastRebuildMs: Double = 0

    var warned: Bool { stage == .warned }

    /// Call once a second while nothing has ever been heard. `silentSinceMs` restarts with every rebuilt tap.
    mutating func check(nowMs: Double, silentSinceMs: Double?, tappedProcessPlaying: Bool) -> Action {
        guard tappedProcessPlaying else {
            playingSinceMs = nil
            return .none
        }
        let playingSince = playingSinceMs ?? nowMs
        playingSinceMs = playingSince
        guard let silentSince = silentSinceMs,
              nowMs - silentSince >= SilenceWatch.thresholdMs,
              nowMs - playingSince >= SilenceWatch.thresholdMs else { return .none }
        switch stage {
        case .watching:
            stage = .rebuiltOnce
            lastRebuildMs = nowMs
            return .rebuild
        case .rebuiltOnce:
            stage = .warned
            return .warn
        case .warned:
            guard nowMs - lastRebuildMs >= SilenceWatch.rebuildEveryMs else { return .none }
            lastRebuildMs = nowMs
            return .rebuild
        }
    }
}

// MARK: bounded queue for diagnostics

/// What waits to be written to stderr. When the reader stops reading, the oldest lines go
/// and are counted; nothing that records audio ever waits on a diagnostic.
struct DropOldestQueue<Item> {
    let limit: Int
    private var items: [Item] = []
    private(set) var dropped = 0

    init(limit: Int) {
        self.limit = max(1, limit)
    }

    var isEmpty: Bool { items.isEmpty }
    var count: Int { items.count }

    mutating func push(_ item: Item) {
        items.append(item)
        if items.count > limit {
            items.removeFirst()
            dropped += 1
        }
    }

    mutating func pop() -> Item? {
        items.isEmpty ? nil : items.removeFirst()
    }

    /// How many were dropped since this was last asked.
    mutating func takeDropped() -> Int {
        defer { dropped = 0 }
        return dropped
    }
}

/// One lock file per output folder and part, so two helpers can never write the same
/// part of the same meeting. The file itself is handled in PartLock.swift; these are the
/// decisions.
enum PartLock {
    static func fileName(part: Int) -> String {
        ".permagent-audiocap.part\(part).lock"
    }

    /// The pid a lock file records, when it holds one.
    static func parsePID(_ text: String) -> Int32? {
        guard let pid = Int32(text.trimmingCharacters(in: .whitespacesAndNewlines)), pid > 0 else { return nil }
        return pid
    }

    /// A lock left behind may be taken over only when the process that wrote it is gone
    /// (or it records no process at all: its writer died before it could).
    static func ownerIsGone(recorded: Int32?, own: Int32, isAlive: (Int32) -> Bool) -> Bool {
        guard let recorded, recorded != own else { return true }
        return !isAlive(recorded)
    }
}

/// Did a file operation fail because the file is already there? Looked for through the
/// chain of underlying errors: AVFoundation's own code (-11823, AVError.fileAlreadyExists),
/// Cocoa's NSFileWriteFileExistsError, or POSIX EEXIST.
enum FileExists {
    static func isCause(_ error: Error?) -> Bool {
        var current = error as NSError?
        var depth = 0
        while let candidate = current, depth < 6 {
            if candidate.domain == "AVFoundationErrorDomain", candidate.code == -11_823 { return true }
            if candidate.domain == NSCocoaErrorDomain, candidate.code == NSFileWriteFileExistsError { return true }
            if candidate.domain == NSPOSIXErrorDomain, candidate.code == Int(EEXIST) { return true }
            current = candidate.userInfo[NSUnderlyingErrorKey] as? NSError
            depth += 1
        }
        return false
    }
}

// MARK: stdout backlog

enum LineKind {
    /// ready, warn, part, stopped: never dropped.
    case control
    /// Only the newest waiting level line is kept.
    case level
    /// Dropped oldest-first when the reader falls behind.
    case pcm
}

/// What waits to be written to stdout. The audio threads only ever append here; a slow
/// reader costs the oldest pcm frames, never a blocked audio thread. The recording files
/// are not affected by anything dropped here.
struct StreamBacklog<Item> {
    private struct Entry {
        let kind: LineKind
        let item: Item
    }

    let maxPCM: Int
    private var entries: [Entry] = []
    private(set) var pcmCount = 0
    private(set) var droppedPCM = 0
    private var overflowing = false

    init(maxPCM: Int) {
        self.maxPCM = max(1, maxPCM)
    }

    var isEmpty: Bool { entries.isEmpty }
    var count: Int { entries.count }

    /// true when this push began an overflow episode: the caller reports it once (`warn gap`).
    /// The episode ends when the backlog has drained to half.
    mutating func push(_ kind: LineKind, _ item: Item) -> Bool {
        switch kind {
        case .control:
            entries.append(Entry(kind: kind, item: item))
            return false
        case .level:
            if let stale = entries.firstIndex(where: { $0.kind == .level }) { entries.remove(at: stale) }
            entries.append(Entry(kind: kind, item: item))
            return false
        case .pcm:
            entries.append(Entry(kind: kind, item: item))
            pcmCount += 1
            guard pcmCount > maxPCM else { return false }
            if let oldest = entries.firstIndex(where: { $0.kind == .pcm }) {
                entries.remove(at: oldest)
                pcmCount -= 1
                droppedPCM += 1
            }
            if overflowing { return false }
            overflowing = true
            return true
        }
    }

    mutating func pop() -> Item? {
        guard !entries.isEmpty else { return nil }
        let first = entries.removeFirst()
        if first.kind == .pcm { pcmCount -= 1 }
        if overflowing, pcmCount <= maxPCM / 2 { overflowing = false }
        return first.item
    }
}

// MARK: JSON lines

enum JSONText {
    static func quote(_ text: String) -> String {
        var out = "\""
        for scalar in text.unicodeScalars {
            switch scalar {
            case "\"": out += "\\\""
            case "\\": out += "\\\\"
            case "\n": out += "\\n"
            case "\r": out += "\\r"
            case "\t": out += "\\t"
            default:
                if scalar.value < 0x20 {
                    out += String(format: "\\u%04x", scalar.value)
                } else {
                    out.unicodeScalars.append(scalar)
                }
            }
        }
        return out + "\""
    }

    /// 0..1 with three decimals, never an exponent or a non-number.
    static func unit(_ value: Double) -> String {
        let clamped = value.isFinite ? min(1, max(0, value)) : 0
        return String(format: "%.3f", clamped)
    }
}

/// Every line the helper writes to stdout. Field order follows Node 0b.
enum Message {
    /// `hostTimeNs` and `wallClockMs` are additions to Node 0b: the host clock (mach absolute
    /// time, in ns) and the wall clock (ms since 1970) at meeting-time zero of this part.
    static func ready(tracks: [String], hostTimeNs: UInt64, wallClockMs: Int64) -> String {
        let list = tracks.map(JSONText.quote).joined(separator: ",")
        return #"{"t":"ready","sampleRate":\#(Int(Wire.pcmRate)),"tracks":[\#(list)],"hostTimeNs":\#(hostTimeNs),"wallClockMs":\#(wallClockMs)}"#
    }

    /// float32 samples as little-endian bytes, base64.
    static func base64LE(_ samples: [Float]) -> String {
        let words = samples.map { $0.bitPattern.littleEndian }
        return words.withUnsafeBufferPointer { Data(buffer: $0).base64EncodedString() }
    }

    static func pcm(track: String, ms: Int64, samples: [Float]) -> String {
        #"{"t":"pcm","track":\#(JSONText.quote(track)),"ms":\#(ms),"n":\#(samples.count),"b64":"\#(base64LE(samples))"}"#
    }

    static func level(me: Double, them: Double) -> String {
        #"{"t":"level","me":\#(JSONText.unit(me)),"them":\#(JSONText.unit(them))}"#
    }

    /// `track`, `ms`, `detail` and `durationMs` are additions to Node 0b, present only when they apply.
    static func warn(code: String, track: String? = nil, ms: Int64? = nil, detail: String? = nil,
                     durationMs: Int64? = nil) -> String {
        var line = #"{"t":"warn","code":\#(JSONText.quote(code))"#
        if let track { line += #","track":\#(JSONText.quote(track))"# }
        if let ms { line += #","ms":\#(ms)"# }
        if let detail { line += #","detail":\#(JSONText.quote(detail))"# }
        if let durationMs { line += #","durationMs":\#(durationMs)"# }
        return line + "}"
    }

    static func part(n: Int, ms: Int64) -> String {
        #"{"t":"part","n":\#(n),"ms":\#(ms)}"#
    }

    /// `captured` is an addition to Node 0b: whether any non-silent audio was recorded on each side.
    ///
    /// `overRange` is an addition: how many samples per side were beyond full scale (they clip in
    /// the archive); it is left out of the line when not given.
    static func stopped(durationMs: Int64, files: [(track: String, file: String)], capturedMe: Bool, capturedThem: Bool,
                        overRange: (me: Int64, them: Int64)? = nil) -> String {
        let list = files.map { "\(JSONText.quote($0.track)):\(JSONText.quote($0.file))" }.joined(separator: ",")
        let clipped = overRange.map { #","overRange":{"me":\#($0.me),"them":\#($0.them)}"# } ?? ""
        return #"{"t":"stopped","durationMs":\#(durationMs),"files":{\#(list)},"captured":{"me":\#(capturedMe),"them":\#(capturedThem)}\#(clipped)}"#
    }

    /// `--probe-system-audio`: the only line that mode prints.
    static func probe(systemAudio: String, detail: String) -> String {
        #"{"t":"probe","systemAudio":\#(JSONText.quote(systemAudio)),"detail":\#(JSONText.quote(detail))}"#
    }
}

// MARK: where the tap's audio is in an IO cycle

/// The channel count of every input stream of the capture device, and which of them are
/// the tap's. Worked out once when the device is built, from what the device itself says:
/// the output device's own input streams (a headset's microphone, say) come first, the tap's
/// stream after them. A cycle whose buffers do not have exactly this shape is refused, so
/// a cycle that arrives without the tap is never read as the other side. The device says
/// how many streams it has and how wide each is, not which one is the tap's: that the
/// tap's come last is assumed (see SystemTap.swift), and acceptance step B5 confirms it.
struct TapLayout: Equatable {
    let channelsPerBuffer: [Int]
    let tap: Range<Int>
    /// Only for `declared`: the other shape the same audio may arrive in, and where the tap is in it.
    var alternative: [Int]? = nil
    var alternativeTap: Range<Int>? = nil

    /// The fallback for a capture device that did not list its streams in a way `plan`
    /// could explain. Accepted at IO time is exactly this: the clock device's own input
    /// buffers, followed by the tap in the shape its own format declares (interleaved, or
    /// one buffer per channel). A cycle without the tap has fewer buffers and is still
    /// refused. What stays ASSUMED, here as in `plan`, is the order: the tap's buffers come
    /// after the device's inputs.
    static func declared(clockDeviceInput: [Int], tapChannels: Int, interleaved: Bool) -> TapLayout? {
        guard tapChannels > 0, clockDeviceInput.allSatisfy({ $0 > 0 }) else { return nil }
        let together = [tapChannels]
        let apart = [Int](repeating: 1, count: tapChannels)
        let first = interleaved || tapChannels == 1 ? together : apart
        let second = interleaved || tapChannels == 1 ? apart : together
        let start = clockDeviceInput.count
        var layout = TapLayout(channelsPerBuffer: clockDeviceInput + first, tap: start..<(start + first.count))
        if second != first {
            layout.alternative = clockDeviceInput + second
            layout.alternativeTap = start..<(start + second.count)
        }
        return layout
    }

    /// Which buffers of a cycle are the tap's, given how many buffers it has and the channel
    /// count of each; nil when the cycle does not have the expected shape.
    func range(bufferCount: Int, channelsAt: (Int) -> Int) -> Range<Int>? {
        func fits(_ shape: [Int]) -> Bool {
            guard shape.count == bufferCount else { return false }
            for index in 0..<bufferCount where channelsAt(index) != shape[index] { return false }
            return true
        }
        if fits(channelsPerBuffer) { return tap }
        if let alternative, let alternativeTap, fits(alternative) { return alternativeTap }
        return nil
    }

    /// nil unless the channel counts say where the tap is without a doubt. Two shapes do:
    ///   - everything the clock device has as input, plus the tap, and nothing else: the tap
    ///     is the streams at the end;
    ///   - exactly the tap's channels and nothing else, in a shape that is NOT the clock
    ///     device's own input (the capture device did not take that input in at all).
    /// A capture device that shows exactly the clock device's own input shape is refused:
    /// that could be the headset's microphone with the tap's stream missing.
    static func plan(captureInput: [Int], clockDeviceInput: [Int], tapChannels: Int) -> TapLayout? {
        guard tapChannels > 0, !captureInput.isEmpty, captureInput.allSatisfy({ $0 > 0 }) else { return nil }
        let total = captureInput.reduce(0, +)
        if total == tapChannels, captureInput != clockDeviceInput, !clockDeviceInput.isEmpty {
            return TapLayout(channelsPerBuffer: captureInput, tap: 0..<captureInput.count)
        }
        guard total == clockDeviceInput.reduce(0, +) + tapChannels else { return nil }
        var sum = 0
        var first = captureInput.count
        while first > 0, sum < tapChannels {
            first -= 1
            sum += captureInput[first]
        }
        guard sum == tapChannels else { return nil }
        return TapLayout(channelsPerBuffer: captureInput, tap: first..<captureInput.count)
    }

    func matches(_ cycle: [Int]) -> Bool {
        range(bufferCount: cycle.count, channelsAt: { cycle[$0] }) != nil
    }
}

// MARK: downmix

enum Downmix {
    /// Every channel of interleaved or planar float32 buffers averaged into one. nil when the
    /// buffers do not agree on a frame count: a stale layout is refused, never reinterpreted.
    /// `silent` is true when every raw sample was exactly zero (two channels that cancel are not silence).
    static func mono(_ buffers: [(samples: UnsafeBufferPointer<Float>, channels: Int)]) -> (samples: [Float], silent: Bool)? {
        var frameCount: Int?
        var channelCount = 0
        for buffer in buffers {
            guard buffer.channels > 0, buffer.samples.count % buffer.channels == 0 else { return nil }
            let frames = buffer.samples.count / buffer.channels
            if let expected = frameCount, expected != frames { return nil }
            frameCount = frames
            channelCount += buffer.channels
        }
        guard let frames = frameCount, frames > 0, channelCount > 0 else { return nil }
        var out = [Float](repeating: 0, count: frames)
        var silent = true
        let scale = 1 / Float(channelCount)
        for buffer in buffers {
            for frame in 0..<frames {
                var sum: Float = 0
                for channel in 0..<buffer.channels {
                    let value = buffer.samples[frame * buffer.channels + channel]
                    if value != 0 { silent = false }
                    if value.isFinite { sum += value }
                }
                out[frame] += sum * scale
            }
        }
        return (out, silent)
    }
}

extension Downmix {
    /// The channels of interleaved or planar float32 buffers, one array each, in order: what the
    /// archive keeps. At most two channels are kept as they are; a source with more (a tap of a
    /// surround device) is averaged into one rather than guessed at. A non-number becomes 0.
    /// nil on the same grounds as `mono`. `silent` is true when every raw sample was exactly zero.
    static func channels(_ buffers: [(samples: UnsafeBufferPointer<Float>, channels: Int)],
                         keeping limit: Int = 2) -> (channels: [[Float]], silent: Bool)? {
        var frameCount: Int?
        var channelCount = 0
        for buffer in buffers {
            guard buffer.channels > 0, buffer.samples.count % buffer.channels == 0 else { return nil }
            let frames = buffer.samples.count / buffer.channels
            if let expected = frameCount, expected != frames { return nil }
            frameCount = frames
            channelCount += buffer.channels
        }
        guard let frames = frameCount, frames > 0, channelCount > 0 else { return nil }
        if channelCount > limit {
            guard let mixed = mono(buffers) else { return nil }
            return ([mixed.samples], mixed.silent)
        }
        var out: [[Float]] = []
        var silent = true
        for buffer in buffers {
            for channel in 0..<buffer.channels {
                var line = [Float](repeating: 0, count: frames)
                for frame in 0..<frames {
                    let value = buffer.samples[frame * buffer.channels + channel]
                    if value != 0 { silent = false }
                    line[frame] = value.isFinite ? value : 0
                }
                out.append(line)
            }
        }
        return (out, silent)
    }

    /// Channels of equal length averaged into one: the live stream's mono (an average, never one channel).
    static func average(_ channels: [[Float]]) -> [Float] {
        guard let first = channels.first else { return [] }
        guard channels.count > 1 else { return first }
        var out = [Float](repeating: 0, count: first.count)
        let scale = 1 / Float(channels.count)
        for channel in channels where channel.count == first.count {
            for index in 0..<first.count { out[index] += channel[index] * scale }
        }
        return out
    }
}

// MARK: the archive's format and its disk

/// What the retained files are. Apple Lossless in `.m4a`, at the source's own rate and channel
/// count, 24 bit; nothing lossy is kept as a fallback.
enum Archive {
    /// Tried in order: 24 bit, then 16 bit if an encoder refuses 24.
    static let bitDepths = [24, 16]
    /// Seconds of media per movie fragment: a kill loses at most the last one.
    static let fragmentSeconds = 5

    /// The rate the file is written at for a source at `rate`: the source's own, rounded to a whole
    /// number of hertz, but never below 44.1 kHz. A source under that (a headset in hands-free mode,
    /// 16 or 24 kHz) is written at 48 kHz, so that if the call moves to a 48 kHz device the rest of
    /// the part is not squeezed down to the headset's rate; the narrow-band audio loses nothing by
    /// being upsampled. Anything an encoder cannot be asked for is written at 48 kHz too.
    static func fileRate(forSource rate: Double) -> Double {
        let whole = rate.rounded()
        return whole >= 44_100 && whole <= 192_000 ? whole : 48_000
    }

    static func settings(rate: Double, channels: Int, bitDepth: Int) -> [String: Any] {
        [AVFormatIDKey: kAudioFormatAppleLossless, AVSampleRateKey: rate, AVNumberOfChannelsKey: channels,
         AVEncoderBitDepthHintKey: bitDepth]
    }

    /// The live stream's converter: the best quality the system offers.
    static func configure(streamConverter converter: AVAudioConverter) {
        converter.sampleRateConverterQuality = AVAudioQuality.max.rawValue
    }
}

/// When the helper stops writing its files because the disk is nearly full. It stops before the
/// disk is full so the files are finished cleanly and the shell is told (`file-failed`, detail
/// `disk-low`); the shell, which asks for more room than this before it starts a part
/// (`meeting_store::MIN_FREE_BYTES`, 512 MiB), then says `audio-not-saved` and leaves this helper
/// streaming for the transcript. The floor MUST stay below the shell's figure, or a part the shell
/// has just started would stop at once.
enum DiskGuard {
    static let floorBytes: UInt64 = 128 * 1024 * 1024
    static let checkEveryTicks = 5

    static func shouldStop(freeBytes: UInt64?) -> Bool {
        guard let freeBytes else { return false }
        return freeBytes < floorBytes
    }

    /// Bytes a normal user may still write on the volume holding `path`; nil when it cannot be read.
    static func freeBytes(at path: String) -> UInt64? {
        var stats = statvfs()
        guard statvfs(path, &stats) == 0 else { return nil }
        return UInt64(stats.f_bavail) * UInt64(stats.f_frsize)
    }
}

/// The microphone's processing. Voice processing (echo cancellation, noise suppression, gain
/// control) is OFF and stays off: with it on, the call app on the same microphone is silenced.
enum MicPolicy {
    static let voiceProcessing = false

    /// What to do about an input node whose voice processing is `current`.
    static func needsChange(current: Bool) -> Bool { current != voiceProcessing }
}

// MARK: which processes a tap may hear

struct ScopedApplicationRoot: Equatable {
    let processID: Int32
    let bundlePath: String?
}

struct ScopedProcess: Equatable {
    let parent: Int32
    let executablePath: String
}

/// One Core Audio process object.
struct AudioProcessInfo: Equatable {
    let object: UInt32
    let pid: Int32
    let bundleID: String
}

enum TapScope: Equatable {
    /// Everything except these process objects (Permagent's own).
    case global(exclude: [UInt32])
    /// Only these process objects: the chosen application and its verified helpers. Never empty.
    case application(include: [UInt32])
    /// An application was asked for and none of its processes could be verified.
    /// No tap is built at all: never a global one, never an empty mixdown.
    case unresolved
}

/// Exact application identity only: no prefix or glob matching, and never the parent.
func matchesIncludedApplication(bundleID: String, processID: Int32,
                                requested: String, parent: Int32, excludedBundle: String?) -> Bool {
    bundleID == requested && processID != parent && bundleID != excludedBundle
}

/// Resolve symlinks before comparing path components, so Chrome.app.other and
/// an executable symlink escaping Chrome.app are never treated as owned helpers.
func executableBelongsToApplication(_ executable: String, bundlePath: String) -> Bool {
    let bundle = URL(fileURLWithPath: bundlePath).resolvingSymlinksInPath().standardizedFileURL
    guard bundle.pathExtension == "app" else { return false }
    let contents = bundle.appendingPathComponent("Contents").pathComponents
    let path = URL(fileURLWithPath: executable).resolvingSymlinksInPath().standardizedFileURL.pathComponents
    return path.count > contents.count && Array(path.prefix(contents.count)) == contents
}

/// A helper needs BOTH a verified ancestry chain and executable ownership.
/// Bundle prefixes alone are never sufficient. Missing or exited processes fail
/// closed, and the selected app's root must still be running.
func selectedApplicationOwner(processID: Int32, bundleID: String,
                              roots: [ScopedApplicationRoot], parent: Int32,
                              excludedBundle: String?,
                              process: (Int32) -> ScopedProcess?) -> Int32? {
    guard processID != parent, bundleID != excludedBundle else { return nil }
    if let root = roots.first(where: { $0.processID == processID }) { return root.processID }
    for root in roots {
        guard let bundlePath = root.bundlePath else { continue }
        var current = processID
        var seen = Set<Int32>()
        for _ in 0..<64 {
            guard current > 1, current != parent, seen.insert(current).inserted,
                  let info = process(current),
                  executableBelongsToApplication(info.executablePath, bundlePath: bundlePath)
            else { break }
            if info.parent == root.processID { return root.processID }
            current = info.parent
        }
    }
    return nil
}

enum ScopeResolver {
    /// Permagent's own processes: this helper, the app that started it, anything descended
    /// from the app, and any process that carries the app's bundle id. WebKit's XPC helpers
    /// are children of launchd, not of the app, so a WKWebView's sound is NOT recognised here
    /// unless Core Audio reports it under the app's bundle id (see the note in main.swift).
    static func isOwn(pid: Int32, bundleID: String, helper: Int32, parent: Int32,
                      excludedBundle: String?, parentOf: (Int32) -> Int32?) -> Bool {
        if pid == helper || pid == parent { return true }
        if let excluded = excludedBundle, !excluded.isEmpty, bundleID == excluded { return true }
        // an orphaned helper's parent is launchd: "descended from launchd" would be everything
        guard parent > 1 else { return false }
        var current = pid
        var seen = Set<Int32>()
        for _ in 0..<64 {
            guard current > 1, seen.insert(current).inserted, let above = parentOf(current) else { return false }
            if above == parent { return true }
            current = above
        }
        return false
    }

    static func global(processes: [AudioProcessInfo], helper: Int32, parent: Int32,
                       excludedBundle: String?, parentOf: (Int32) -> Int32?) -> TapScope {
        let own = processes.filter {
            isOwn(pid: $0.pid, bundleID: $0.bundleID, helper: helper, parent: parent,
                  excludedBundle: excludedBundle, parentOf: parentOf)
        }
        return .global(exclude: own.map(\.object).sorted())
    }

    /// Each process with the root application that owns it, or nil.
    static func owners(processes: [AudioProcessInfo], roots: [ScopedApplicationRoot], helper: Int32,
                       parent: Int32, excludedBundle: String?,
                       process: (Int32) -> ScopedProcess?) -> [(process: AudioProcessInfo, owner: Int32?)] {
        processes.map { candidate in
            let owner: Int32? = candidate.pid == helper ? nil : selectedApplicationOwner(
                processID: candidate.pid, bundleID: candidate.bundleID, roots: roots, parent: parent,
                excludedBundle: excludedBundle, process: process)
            return (candidate, owner)
        }
    }

    static func application(processes: [AudioProcessInfo], roots: [ScopedApplicationRoot], helper: Int32,
                            parent: Int32, excludedBundle: String?,
                            process: (Int32) -> ScopedProcess?) -> TapScope {
        let include = owners(processes: processes, roots: roots, helper: helper, parent: parent,
                             excludedBundle: excludedBundle, process: process)
            .filter { $0.owner != nil }
            .map { $0.process.object }
            .sorted()
        return include.isEmpty ? .unresolved : .application(include: include)
    }
}
