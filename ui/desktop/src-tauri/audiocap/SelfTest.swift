// SelfTest.swift — `permagent-audiocap --self-test`.
//
// Exercises the pure logic in Core.swift, plus the two buffer readers (TapBuffers.mono,
// MicBuffers.firstChannel) on buffers built in memory, and exits 0 (all passed) or 1 (each
// failing check is named on stdout). It opens no audio device, creates no tap and asks for
// no permission; the only thing it touches outside memory is a temporary folder (the
// symlink-escape check, and the lossless archive checks in SelfTestArchive.swift, which
// write real Apple Lossless files there and remove them). A failing check is collected, never trapped on, so the exit code
// is always 0 or 1. The build script runs it before the helper is staged.

import AVFoundation
import CoreAudio
import Foundation

enum SelfTest {
    final class Checker {
        var count = 0
        var failures: [String] = []

        func check(_ name: String, _ passed: Bool) {
            count += 1
            if !passed { failures.append(name) }
        }
    }

    private static func near(_ a: Double, _ b: Double, _ tolerance: Double = 1e-6) -> Bool {
        abs(a - b) <= tolerance
    }

    private static func parsed(_ argv: [String]) -> Args? {
        try? Args.parse(argv).get()
    }

    static func run() -> Int32 {
        let c = Checker()
        checkArguments(c)
        checkCommands(c)
        checkLevels(c)
        checkFrames(c)
        checkClock(c)
        checkTimeline(c)
        checkLadders(c)
        checkRates(c)
        checkSilence(c)
        checkBacklog(c)
        checkMessages(c)
        checkDownmix(c)
        checkTapBuffers(c)
        checkMicBuffers(c)
        checkDiagnostics(c)
        checkScope(c)
        checkArchive(c)
        if c.failures.isEmpty {
            print("PASS \(c.count) checks: arguments, commands, level mapping and hold, frame slicing, meeting clock, sleep watch, run and gap decisions, retry ladders, rate estimator, silence watch, stdout backlog, protocol lines, tap layout, downmix, buffer readers, diagnostics queue, part lock rules, file-exists errors, tap scope, lossless archive (Apple Lossless round trip, crash tolerance, converter quality, voice processing off, disk guard)")
            return 0
        }
        for name in c.failures { print("FAIL \(name)") }
        print("FAILED \(c.failures.count) of \(c.count) checks")
        return 1
    }

    // MARK: arguments

    private static func checkArguments(_ c: Checker) {
        let full = parsed(["--out", "/tmp/meeting", "--parent-pid", "42", "--sides", "both", "--mic-device", "auto",
                           "--exclude-bundle-id", "ai.permagent.desktop"])
        c.check("args: full v2 line parses", full != nil)
        c.check("args: out", full?.outDir == "/tmp/meeting")
        c.check("args: parent pid", full?.parentPID == 42)
        c.check("args: sides", full?.sides == .both)
        c.check("args: mic auto is nil", full?.micDevice == nil)
        c.check("args: exclude", full?.excludeBundleID == "ai.permagent.desktop")
        c.check("args: record mode, part 0", full?.mode == .record && full?.part == 0 && full?.startMs == 0)
        c.check("args: mic uid kept", parsed(["--out", "d", "--mic-device", "BuiltInMicrophoneDevice"])?.micDevice == "BuiltInMicrophoneDevice")
        c.check("args: sides default both", parsed(["--out", "d"])?.sides == .both)
        c.check("args: sides mic", parsed(["--out", "d", "--sides", "mic"])?.sides == .mic)
        c.check("args: sides system", parsed(["--out", "d", "--sides", "system"])?.sides == .system)
        c.check("args: include", parsed(["--out", "d", "--include-bundle-id", "us.zoom.xos",
                                         "--exclude-bundle-id", "ai.permagent.desktop"])?.includeBundleID == "us.zoom.xos")
        c.check("args: include equal to exclude refused",
                parsed(["--out", "d", "--include-bundle-id", "a.b", "--exclude-bundle-id", "a.b"]) == nil)
        c.check("args: unknown flag refused", parsed(["--out", "d", "--bogus"]) == nil)
        c.check("args: v1 flag refused", parsed(["--out", "d", "--chunk-seconds", "45"]) == nil)
        c.check("args: missing value refused", parsed(["--out"]) == nil)
        c.check("args: flag as value refused", parsed(["--out", "--sides", "mic"]) == nil)
        c.check("args: empty value refused", parsed(["--out", "d", "--include-bundle-id", ""]) == nil)
        c.check("args: repeated flag refused", parsed(["--out", "d", "--out", "e"]) == nil)
        c.check("args: bad sides refused", parsed(["--out", "d", "--sides", "loud"]) == nil)
        c.check("args: bad pid refused", parsed(["--out", "d", "--parent-pid", "zero"]) == nil)
        c.check("args: out required", parsed(["--sides", "mic"]) == nil)
        let part = parsed(["--out", "d", "--part", "2", "--start-ms", "61500"])
        c.check("args: part and start", part?.part == 2 && part?.startMs == 61_500)
        c.check("args: part needs start", parsed(["--out", "d", "--part", "1"]) == nil)
        c.check("args: start needs part", parsed(["--out", "d", "--start-ms", "5"]) == nil)
        c.check("args: negative start refused", parsed(["--out", "d", "--part", "1", "--start-ms", "-5"]) == nil)
        c.check("args: part 0 with start 0", parsed(["--out", "d", "--part", "0", "--start-ms", "0"])?.part == 0)
        c.check("args: highest part", parsed(["--out", "d", "--part", "9999", "--start-ms", "1"])?.part == 9_999)
        c.check("args: part too high refused", parsed(["--out", "d", "--part", "10000", "--start-ms", "1"]) == nil)
        c.check("args: negative part refused", parsed(["--out", "d", "--part", "-1", "--start-ms", "1"]) == nil)
        c.check("args: part not a number refused", parsed(["--out", "d", "--part", "two", "--start-ms", "1"]) == nil)
        c.check("args: probe mode", parsed(["--probe-system-audio"])?.mode == .probeSystemAudio)
        c.check("args: probe with another mode refused", parsed(["--probe-system-audio", "--self-test"]) == nil)
        c.check("args: self-test mode", parsed(["--self-test"])?.mode == .selfTest)
        c.check("args: version mode", parsed(["--version"])?.mode == .version)
        c.check("args: scope listing needs include", parsed(["--list-source-scope"]) == nil)
        c.check("args: scope listing", parsed(["--list-source-scope", "--include-bundle-id", "a.b"])?.mode == .listSourceScope)
        c.check("args: two modes refused", parsed(["--self-test", "--version"]) == nil)
        c.check("sides: tracks", Sides.mic.tracks == ["me"] && Sides.system.tracks == ["them"] && Sides.both.tracks == ["me", "them"])
        c.check("sides: which sources", Sides.mic.hasMic && !Sides.mic.hasSystem && Sides.system.hasSystem && !Sides.system.hasMic)
    }

    // MARK: commands

    private static func checkCommands(_ c: Checker) {
        c.check("command: pause", Command.parse("pause") == .pause)
        c.check("command: resume", Command.parse("resume") == .resume)
        c.check("command: stop, with stray whitespace", Command.parse("  stop\r") == .stop)
        c.check("command: mic auto", Command.parse("mic auto") == .mic(uid: nil))
        c.check("command: mic uid keeps inner spaces", Command.parse("mic  USB Audio Device ") == .mic(uid: "USB Audio Device"))
        c.check("command: mic needs a value", Command.parse("mic") == nil && Command.parse("mic   ") == nil)
        c.check("command: case matters", Command.parse("PAUSE") == nil)
        c.check("command: nothing", Command.parse("") == nil)
        c.check("command: anything else", Command.parse("pause now") == nil && Command.parse("microphone auto") == nil)
    }

    // MARK: level

    private static func checkLevels(_ c: Checker) {
        c.check("level: 0 dB is 1", near(Level.fromRMS(1), 1))
        c.check("level: -60 dB is 0", near(Level.fromRMS(0.001), 0))
        c.check("level: -30 dB is 0.5", near(Level.fromRMS(pow(10, -1.5)), 0.5))
        c.check("level: silence is 0", Level.fromRMS(0) == 0)
        c.check("level: over full scale clamps", Level.fromRMS(2) == 1)
        c.check("level: below the floor clamps", Level.fromRMS(0.000_01) == 0)
        c.check("level: not a number is 0", Level.fromRMS(.nan) == 0)
        var window = LevelWindow()
        window.add([0.5, -0.5])
        c.check("level: window rms", near(window.take() ?? -1, 0.899_656_668, 1e-6))
        c.check("level: an empty window is not a level", window.take() == nil)
        window.add([0, 0])
        c.check("level: silence that arrived is 0", window.take() == 0)

        var hold = LevelHold()
        c.check("hold: a value passes through", hold.next(0.5) == 0.5)
        c.check("hold: one empty tick repeats it", hold.next(nil) == 0.5)
        c.check("hold: a second empty tick is 0", hold.next(nil) == 0 && hold.next(nil) == 0)
        c.check("hold: starts again with audio", hold.next(0.2) == 0.2 && hold.next(nil) == 0.2)
        hold.reset()
        c.check("hold: reset reads 0", hold.next(nil) == 0)
    }

    // MARK: frames

    private static func checkFrames(_ c: Checker) {
        var slicer = FrameSlicer(frameSamples: 4)
        c.check("frames: short push holds", slicer.push([1, 2, 3]).isEmpty)
        let cut = slicer.push([4, 5, 6, 7, 8, 9])
        c.check("frames: exact frames", cut == [[1, 2, 3, 4], [5, 6, 7, 8]])
        c.check("frames: remainder waits", slicer.pending == [9])
        c.check("frames: flush pads with zeros", slicer.flush() == [9, 0, 0, 0])
        c.check("frames: flush of nothing", slicer.flush() == nil)
        var real = FrameSlicer(frameSamples: Wire.frameSamples)
        let out = real.push([Float](repeating: 0.25, count: 4_000))
        c.check("frames: 1600 each", out.count == 2 && out.allSatisfy { $0.count == 1_600 } && real.pending.count == 800)
    }

    // MARK: clock

    private static func checkClock(_ c: Checker) {
        // 125/3 ns per tick is Apple silicon's timebase
        let clock = MeetingClock(originHost: 1_000, startOffsetMs: 5_000, numer: 125, denom: 3)
        c.check("clock: one second of ticks", near(clock.partMs(host: 1_000 + 24_000_000), 1_000, 1e-6))
        c.check("clock: origin is 0", clock.partMs(host: 1_000) == 0)
        c.check("clock: before the origin is negative", clock.partMs(host: 0) < 0)
        c.check("clock: meeting time adds the part's start", clock.meetingMs(partMs: 1_234.4) == 6_234)
        let intel = MeetingClock(originHost: 0, startOffsetMs: 0, numer: 1, denom: 1)
        c.check("clock: nanosecond timebase", near(intel.partMs(host: 2_500_000), 2.5))
        c.check("stamp: missing uses arrival", near(HostStamp.sanitize(stampMs: nil, arrivalMs: 1_000, durationMs: 100), 900))
        c.check("stamp: plausible is kept", near(HostStamp.sanitize(stampMs: 880, arrivalMs: 1_000, durationMs: 100), 880))
        c.check("stamp: future is refused", near(HostStamp.sanitize(stampMs: 1_100, arrivalMs: 1_000, durationMs: 100), 900))
        c.check("stamp: stale is refused", near(HostStamp.sanitize(stampMs: -1_200, arrivalMs: 1_000, durationMs: 100), 900))
        c.check("stamp: not a number is refused", near(HostStamp.sanitize(stampMs: .nan, arrivalMs: 1_000, durationMs: 100), 900))
        c.check("stamp: 5 ms ahead is the limit", HostStamp.sanitize(stampMs: 1_005, arrivalMs: 1_000, durationMs: 100) == 1_005
            && HostStamp.sanitize(stampMs: 1_005.5, arrivalMs: 1_000, durationMs: 100) == 900)
        c.check("stamp: 2 s stale is the limit", HostStamp.sanitize(stampMs: -1_100, arrivalMs: 1_000, durationMs: 100) == -1_100
            && HostStamp.sanitize(stampMs: -1_100.5, arrivalMs: 1_000, durationMs: 100) == 900)

        c.check("nanos: Apple silicon timebase", MeetingClock.nanos(ticks: 24_000_000, numer: 125, denom: 3) == 1_000_000_000)
        c.check("nanos: nanosecond timebase", MeetingClock.nanos(ticks: 7, numer: 1, denom: 1) == 7)
        c.check("nanos: months of uptime do not overflow",
                MeetingClock.nanos(ticks: 3_000_000_000_000_000, numer: 125, denom: 3) == 125_000_000_000_000_000)

        var sleep = SleepWatch()
        c.check("sleep: first reading is a baseline", sleep.check(awakeMs: 1_000, continuousMs: 5_000) == nil)
        c.check("sleep: awake", sleep.check(awakeMs: 2_000, continuousMs: 6_000) == nil)
        c.check("sleep: two minutes asleep", sleep.check(awakeMs: 3_000, continuousMs: 127_000) == 120_000)
        c.check("sleep: reported once", sleep.check(awakeMs: 4_000, continuousMs: 128_000) == nil)
        c.check("sleep: under a second is not a sleep", sleep.check(awakeMs: 5_000, continuousMs: 129_500) == nil)
    }

    // MARK: runs, gaps, padding

    private static func checkTimeline(_ c: Checker) {
        var run = RunTimeline()
        c.check("run: first buffer starts", run.cause(heardMs: 500, rate: 48_000) == .start)
        c.check("run: base is when it was heard", near(run.begin(heardMs: 500, rate: 48_000, floorMs: 0), 500))
        run.advance(heardMs: 500, frames: 4_800)
        c.check("run: next buffer continues", run.cause(heardMs: 600, rate: 48_000) == nil)
        run.advance(heardMs: 600, frames: 4_800)
        c.check("run: counted in samples", near(run.expectedMs ?? -1, 700))
        c.check("run: 240 ms late continues", run.cause(heardMs: 940, rate: 48_000) == nil)
        c.check("run: 300 ms late is a gap", run.cause(heardMs: 1_000, rate: 48_000) == .deliveryGap)
        c.check("run: another rate ends it", run.cause(heardMs: 700, rate: 16_000) == .rateChange)
        run.invalidate()
        c.check("run: after a pause it resumes", !run.hasRun && run.cause(heardMs: 2_000, rate: 48_000) == .resume)
        c.check("run: never before what is written", near(run.begin(heardMs: 100, rate: 48_000, floorMs: 180), 180))
        c.check("run: never before the meeting", near(run.begin(heardMs: -50, rate: 48_000, floorMs: 0), 0))

        // 100 ms buffers that arrive every 110 ms: no single gap, but the run falls behind
        var lagging = RunTimeline()
        _ = lagging.begin(heardMs: 0, rate: 48_000, floorMs: 0)
        var firstAt = -1
        var firstCause: RunTimeline.Cause?
        for k in 0..<40 {
            let heard = Double(k) * 110
            if let cause = lagging.cause(heardMs: heard, rate: 48_000) {
                firstAt = k
                firstCause = cause
                break
            }
            lagging.advance(heardMs: heard, frames: 4_800)
        }
        c.check("run: accumulated lag resyncs past 250 ms", firstAt == 26 && firstCause == .lag)

        // a source that runs fast is left alone: nothing is ever cut out
        var fast = RunTimeline()
        _ = fast.begin(heardMs: 0, rate: 48_000, floorMs: 0)
        var disturbed = false
        for k in 0..<200 {
            let heard = Double(k) * 95
            if fast.cause(heardMs: heard, rate: 48_000) != nil { disturbed = true }
            fast.advance(heardMs: heard, frames: 4_800)
        }
        c.check("run: a fast source is not cut", !disturbed)
    }

    // MARK: retry ladders

    private static func checkLadders(_ c: Checker) {
        let mic = (1...6).map { RetryLadder.micDelay(failures: $0) }
        c.check("retry: microphone 1, 2, 4, then 5", mic == [1, 2, 4, 5, 5, 5])
        c.check("retry: microphone never below 1", RetryLadder.micDelay(failures: 0) == 1)
        let tap = (1...4).map { RetryLadder.tapDelay(failures: $0) }
        c.check("retry: tap 2, 5, then 15", tap == [2, 5, 15, 15])
    }

    // MARK: mislabelled rates

    private static func checkRates(_ c: Checker) {
        // a hands-free headset: 16 kHz arriving under a 48 kHz label, 10 ms at a time
        var headset = RateEstimator()
        var firedAt = -1
        var firedRate: Double = 0
        for k in 0...400 {
            if let rate = headset.observe(heardMs: Double(k) * 10, frames: 160, labelled: 48_000) {
                firedAt = k
                firedRate = rate
                break
            }
        }
        c.check("rate: wrong label is corrected after two windows", firedAt == 300 && firedRate == 16_000)

        var honest = RateEstimator()
        var honestFired = false
        for k in 0..<600 where honest.observe(heardMs: Double(k) * 10, frames: 480, labelled: 48_000) != nil {
            honestFired = true
        }
        c.check("rate: right label is left alone", !honestFired)

        // one buffer in ten lost: slow, but not another standard rate
        var lossy = RateEstimator()
        var lossyFired = false
        for k in 0..<1_000 where k % 10 != 9 {
            if lossy.observe(heardMs: Double(k) * 10, frames: 480, labelled: 48_000) != nil { lossyFired = true }
        }
        c.check("rate: lost buffers do not relabel", !lossyFired)

        // a third lost lands near 32 kHz once, then recovers: one window is not enough
        var blip = RateEstimator()
        var blipFired = false
        for k in 0..<600 {
            if k >= 150, k < 300, k % 3 == 2 { continue }
            if blip.observe(heardMs: Double(k) * 10, frames: 480, labelled: 48_000) != nil { blipFired = true }
        }
        c.check("rate: one odd window does not relabel", !blipFired)

        // reset forgets a half-made case: one agreeing window, then a rebuilt source
        var rebuilt = RateEstimator()
        for k in 0..<200 { _ = rebuilt.observe(heardMs: Double(k) * 10, frames: 160, labelled: 48_000) }
        rebuilt.reset()
        var rebuiltAt = -1
        for k in 0...400 where rebuilt.observe(heardMs: Double(k) * 10, frames: 160, labelled: 48_000) != nil {
            rebuiltAt = k
            break
        }
        c.check("rate: reset starts the evidence again", rebuiltAt == 300)

        c.check("rate: nearest standard", RateEstimator.nearestStandard(44_000) == 44_100)
        c.check("rate: nothing near", RateEstimator.nearestStandard(20_000) == nil)
        c.check("rate: nonsense", RateEstimator.nearestStandard(0) == nil && RateEstimator.nearestStandard(.nan) == nil)
    }

    // MARK: silence watch

    private static func checkSilence(_ c: Checker) {
        var watch = SilenceWatch()
        c.check("silence: not at once", watch.check(nowMs: 0, silentSinceMs: 0, tappedProcessPlaying: true) == .none)
        c.check("silence: not at 9 s", watch.check(nowMs: 9_000, silentSinceMs: 0, tappedProcessPlaying: true) == .none)
        c.check("silence: at 10 s only a rebuild", watch.check(nowMs: 10_000, silentSinceMs: 0, tappedProcessPlaying: true) == .rebuild && !watch.warned)
        // the rebuilt tap's silence starts again
        c.check("silence: the new tap gets its ten seconds", watch.check(nowMs: 15_000, silentSinceMs: 10_500, tappedProcessPlaying: true) == .none)
        c.check("silence: then the hint", watch.check(nowMs: 20_500, silentSinceMs: 10_500, tappedProcessPlaying: true) == .warn && watch.warned)
        c.check("silence: the hint is raised once", watch.check(nowMs: 21_500, silentSinceMs: 10_500, tappedProcessPlaying: true) == .none)
        c.check("silence: rebuilt again 30 s after the last rebuild", watch.check(nowMs: 39_000, silentSinceMs: 10_500, tappedProcessPlaying: true) == .none
            && watch.check(nowMs: 40_000, silentSinceMs: 10_500, tappedProcessPlaying: true) == .rebuild)
        c.check("silence: and every 30 s after", watch.check(nowMs: 45_000, silentSinceMs: 40_500, tappedProcessPlaying: true) == .none
            && watch.check(nowMs: 70_000, silentSinceMs: 40_500, tappedProcessPlaying: true) == .rebuild)

        var idle = SilenceWatch()
        c.check("silence: nothing playing is not a problem", idle.check(nowMs: 20_000, silentSinceMs: 0, tappedProcessPlaying: false) == .none)
        c.check("silence: playing must last", idle.check(nowMs: 21_000, silentSinceMs: 0, tappedProcessPlaying: true) == .none
            && idle.check(nowMs: 30_000, silentSinceMs: 0, tappedProcessPlaying: true) == .none)
        c.check("silence: ten seconds of playing", idle.check(nowMs: 31_000, silentSinceMs: 0, tappedProcessPlaying: true) == .rebuild)
        c.check("silence: a pause in playing starts the count again", idle.check(nowMs: 32_000, silentSinceMs: 31_500, tappedProcessPlaying: false) == .none
            && idle.check(nowMs: 45_000, silentSinceMs: 31_500, tappedProcessPlaying: true) == .none
            && idle.check(nowMs: 55_000, silentSinceMs: 31_500, tappedProcessPlaying: true) == .warn)

        var audible = SilenceWatch()
        c.check("silence: not while audio arrives", audible.check(nowMs: 50_000, silentSinceMs: nil, tappedProcessPlaying: true) == .none
            && audible.check(nowMs: 70_000, silentSinceMs: nil, tappedProcessPlaying: true) == .none)
    }

    // MARK: stdout backlog

    private static func checkBacklog(_ c: Checker) {
        var pcm = StreamBacklog<Int>(maxPCM: 3)
        let quiet = !pcm.push(.pcm, 1) && !pcm.push(.pcm, 2) && !pcm.push(.pcm, 3)
        c.check("backlog: under the limit nothing is dropped", quiet && pcm.droppedPCM == 0)
        c.check("backlog: overflow is reported", pcm.push(.pcm, 4))
        c.check("backlog: reported once per episode", !pcm.push(.pcm, 5))
        c.check("backlog: oldest dropped", pcm.droppedPCM == 2 && pcm.pcmCount == 3)
        c.check("backlog: order kept", pcm.pop() == 3 && pcm.pop() == 4)
        let refilled = !pcm.push(.pcm, 6) && !pcm.push(.pcm, 7)
        c.check("backlog: episode ends at half", refilled && pcm.push(.pcm, 8))
        c.check("backlog: after the second overflow", pcm.pop() == 6 && pcm.pop() == 7 && pcm.pop() == 8 && pcm.pop() == nil)

        var mixed = StreamBacklog<String>(maxPCM: 2)
        _ = mixed.push(.level, "level-1")
        _ = mixed.push(.control, "ready")
        _ = mixed.push(.level, "level-2")
        c.check("backlog: only the newest level waits", mixed.count == 2)
        for index in 0..<10 { _ = mixed.push(.pcm, "pcm-\(index)") }
        _ = mixed.push(.control, "stopped")
        var drained: [String] = []
        while let next = mixed.pop() { drained.append(next) }
        c.check("backlog: control lines survive an overflow", drained == ["ready", "level-2", "pcm-8", "pcm-9", "stopped"])
    }

    // MARK: protocol lines

    private static func checkMessages(_ c: Checker) {
        c.check("json: ready", Message.ready(tracks: ["me", "them"], hostTimeNs: 123, wallClockMs: 456)
            == #"{"t":"ready","sampleRate":16000,"tracks":["me","them"],"hostTimeNs":123,"wallClockMs":456}"#)
        c.check("json: ready, one side", Message.ready(tracks: ["me"], hostTimeNs: 0, wallClockMs: 1_795_000_000_000)
            == #"{"t":"ready","sampleRate":16000,"tracks":["me"],"hostTimeNs":0,"wallClockMs":1795000000000}"#)
        // 1.0 is 00 00 80 3F and -1.0 is 00 00 80 BF, little-endian
        c.check("json: float32 little-endian base64", Message.base64LE([1, -1]) == "AACAPwAAgL8=")
        c.check("json: pcm", Message.pcm(track: "me", ms: 1_200, samples: [1, -1])
            == #"{"t":"pcm","track":"me","ms":1200,"n":2,"b64":"AACAPwAAgL8="}"#)
        c.check("json: a full frame is 8536 characters",
                Message.base64LE([Float](repeating: 0, count: Wire.frameSamples)).count == 8_536)
        c.check("json: level", Message.level(me: 0.5, them: 0) == #"{"t":"level","me":0.500,"them":0.000}"#)
        c.check("json: level clamps", Message.level(me: 7, them: .nan) == #"{"t":"level","me":1.000,"them":0.000}"#)
        c.check("json: bare warn", Message.warn(code: "mic-gone") == #"{"t":"warn","code":"mic-gone"}"#)
        c.check("json: warn with track and time", Message.warn(code: "gap", track: "them", ms: 10)
            == #"{"t":"warn","code":"gap","track":"them","ms":10}"#)
        c.check("json: warn with detail", Message.warn(code: "no-system-audio", detail: "silent-so-far")
            == #"{"t":"warn","code":"no-system-audio","detail":"silent-so-far"}"#)
        c.check("json: the all-clear", Message.warn(code: "no-system-audio", detail: "cleared")
            == #"{"t":"warn","code":"no-system-audio","detail":"cleared"}"#)
        c.check("json: sleep", Message.warn(code: "gap", ms: 9_000, detail: "sleep", durationMs: 120_000)
            == #"{"t":"warn","code":"gap","ms":9000,"detail":"sleep","durationMs":120000}"#)
        c.check("json: file failed", Message.warn(code: "file-failed", track: "me", ms: 300_000)
            == #"{"t":"warn","code":"file-failed","track":"me","ms":300000}"#)
        c.check("json: probe", Message.probe(systemAudio: "granted", detail: "samples-returned")
            == #"{"t":"probe","systemAudio":"granted","detail":"samples-returned"}"#)
        c.check("json: part", Message.part(n: 2, ms: 61_500) == #"{"t":"part","n":2,"ms":61500}"#)
        c.check("json: stopped", Message.stopped(durationMs: 5_000, files: [("me", "me.m4a"), ("them", "them.m4a")],
                                                 capturedMe: true, capturedThem: false)
            == #"{"t":"stopped","durationMs":5000,"files":{"me":"me.m4a","them":"them.m4a"},"captured":{"me":true,"them":false}}"#)
        c.check("json: stopped with nothing finished", Message.stopped(durationMs: 0, files: [], capturedMe: false, capturedThem: false)
            == #"{"t":"stopped","durationMs":0,"files":{},"captured":{"me":false,"them":false}}"#)
        c.check("json: quoting", JSONText.quote("a\"b\\c\n\u{1}") == "\"a\\\"b\\\\c\\n\\u0001\"")
    }

    // MARK: downmix

    private static func checkDownmix(_ c: Checker) {
        // where the tap's audio is: the clock device's own inputs first, then the tap
        c.check("layout: tap alone", TapLayout.plan(captureInput: [2], clockDeviceInput: [], tapChannels: 2)
            == TapLayout(channelsPerBuffer: [2], tap: 0..<1))
        c.check("layout: after a stereo input", TapLayout.plan(captureInput: [2, 2], clockDeviceInput: [2], tapChannels: 2)
            == TapLayout(channelsPerBuffer: [2, 2], tap: 1..<2))
        c.check("layout: one buffer per tap channel", TapLayout.plan(captureInput: [1, 1, 1], clockDeviceInput: [1], tapChannels: 2)
            == TapLayout(channelsPerBuffer: [1, 1, 1], tap: 1..<3))
        c.check("layout: input shaped differently, channels still add up", TapLayout.plan(captureInput: [1, 1, 2], clockDeviceInput: [2], tapChannels: 2)
            == TapLayout(channelsPerBuffer: [1, 1, 2], tap: 2..<3))
        c.check("layout: the device's own stereo input is never taken for the tap",
                TapLayout.plan(captureInput: [2], clockDeviceInput: [2], tapChannels: 2) == nil)
        c.check("layout: the device's input was not taken in, and the tap cannot be mistaken for it",
                TapLayout.plan(captureInput: [2], clockDeviceInput: [1], tapChannels: 2) == TapLayout(channelsPerBuffer: [2], tap: 0..<1)
                    && TapLayout.plan(captureInput: [1, 1], clockDeviceInput: [2], tapChannels: 2) == TapLayout(channelsPerBuffer: [1, 1], tap: 0..<2))
        c.check("layout: too many channels", TapLayout.plan(captureInput: [2, 4], clockDeviceInput: [2], tapChannels: 2) == nil)
        c.check("layout: tap channels must end on a buffer", TapLayout.plan(captureInput: [1, 3], clockDeviceInput: [2], tapChannels: 2) == nil)
        c.check("layout: nothing", TapLayout.plan(captureInput: [], clockDeviceInput: [], tapChannels: 2) == nil
            && TapLayout.plan(captureInput: [2], clockDeviceInput: [], tapChannels: 0) == nil)
        let shape = TapLayout(channelsPerBuffer: [2, 2], tap: 1..<2)
        c.check("layout: a cycle must have exactly this shape", shape.matches([2, 2]) && !shape.matches([2]) && !shape.matches([2, 1, 1]))
        c.check("layout: which buffers are the tap's", shape.range(bufferCount: 2, channelsAt: { [2, 2][$0] }) == 1..<2)
        // an output with no inputs of its own: only the tap can be there, in either of its two shapes
        let declared = TapLayout.declared(clockDeviceInput: [], tapChannels: 2, interleaved: true)
        c.check("layout: declared shape, interleaved first", declared?.channelsPerBuffer == [2] && declared?.alternative == [1, 1])
        c.check("layout: declared shape accepts both forms of the tap and nothing else",
                declared?.range(bufferCount: 1, channelsAt: { _ in 2 }) == 0..<1
                    && declared?.range(bufferCount: 2, channelsAt: { _ in 1 }) == 0..<2
                    && declared?.matches([2, 2]) == false && declared?.matches([1]) == false && declared?.matches([4]) == false)
        c.check("layout: declared shape, one buffer per channel first",
                TapLayout.declared(clockDeviceInput: [], tapChannels: 2, interleaved: false)?.channelsPerBuffer == [1, 1])
        c.check("layout: a mono tap has one shape", TapLayout.declared(clockDeviceInput: [], tapChannels: 1, interleaved: false)?.alternative == nil
            && TapLayout.declared(clockDeviceInput: [], tapChannels: 0, interleaved: true) == nil)
        // the fallback for an output device with a stereo input of its own: its input, then the tap
        let behindInput = TapLayout.declared(clockDeviceInput: [2], tapChannels: 2, interleaved: true)
        c.check("layout: declared after the device's inputs",
                behindInput?.channelsPerBuffer == [2, 2] && behindInput?.tap == 1..<2
                    && behindInput?.alternative == [2, 1, 1] && behindInput?.alternativeTap == 1..<3)
        c.check("layout: declared fallback takes the tap from behind the inputs, in either shape",
                behindInput?.range(bufferCount: 2, channelsAt: { _ in 2 }) == 1..<2
                    && behindInput?.range(bufferCount: 3, channelsAt: { [2, 1, 1][$0] }) == 1..<3)
        c.check("layout: declared fallback still refuses a cycle without the tap",
                behindInput?.matches([2]) == false && behindInput?.matches([1, 1]) == false && behindInput?.matches([2, 2, 2]) == false)

        func matches(_ mixed: (samples: [Float], silent: Bool)?, _ expected: [Float], silent: Bool) -> Bool {
            guard let mixed, mixed.samples.count == expected.count, mixed.silent == silent else { return false }
            return zip(mixed.samples, expected).allSatisfy { abs($0 - $1) < 0.000_01 }
        }
        let left: [Float] = [0.2, 0.4, -0.8]
        let right: [Float] = [0.4, 0.8, 0.2]
        let short: [Float] = [0.4]
        let interleaved: [Float] = [0.2, 0.4, 0.4, 0.8, -0.8, 0.2]
        let antiPhase: [Float] = [0.5, -0.5, -0.5, 0.5]
        let zeros: [Float] = [0, 0, 0, 0]
        let broken: [Float] = [.nan, 0.5]
        let odd: [Float] = [0.1, 0.2, 0.3]
        left.withUnsafeBufferPointer { l in
            right.withUnsafeBufferPointer { r in
                c.check("downmix: planar stereo", matches(Downmix.mono([(samples: l, channels: 1), (samples: r, channels: 1)]),
                                                          [0.3, 0.6, -0.3], silent: false))
                short.withUnsafeBufferPointer { s in
                    c.check("downmix: mismatched buffers refused", Downmix.mono([(samples: l, channels: 1), (samples: s, channels: 1)]) == nil)
                }
            }
        }
        interleaved.withUnsafeBufferPointer { p in
            c.check("downmix: interleaved stereo", matches(Downmix.mono([(samples: p, channels: 2)]), [0.3, 0.6, -0.3], silent: false))
        }
        antiPhase.withUnsafeBufferPointer { p in
            c.check("downmix: channels that cancel are not silence", matches(Downmix.mono([(samples: p, channels: 2)]), [0, 0], silent: false))
        }
        zeros.withUnsafeBufferPointer { p in
            c.check("downmix: digital silence is seen", matches(Downmix.mono([(samples: p, channels: 2)]), [0, 0], silent: true))
        }
        broken.withUnsafeBufferPointer { p in
            c.check("downmix: a non-number becomes 0", matches(Downmix.mono([(samples: p, channels: 2)]), [0.25], silent: false))
        }
        odd.withUnsafeBufferPointer { p in
            c.check("downmix: a partial frame is refused", Downmix.mono([(samples: p, channels: 2)]) == nil)
        }
        c.check("downmix: nothing is refused", Downmix.mono([]) == nil)
    }

    // MARK: the buffer readers, on buffers built in memory

    private static func checkTapBuffers(_ c: Checker) {
        func matches(_ mixed: (samples: [Float], silent: Bool)?, _ expected: [Float]) -> Bool {
            guard let mixed, mixed.samples.count == expected.count else { return false }
            return zip(mixed.samples, expected).allSatisfy { abs($0 - $1) < 0.000_01 }
        }
        // a headset as output: its own stereo microphone first, then the tap's interleaved stereo
        var deviceInput: [Float] = [0.9, 0.9, 0.9, 0.9]
        var tapAudio: [Float] = [0.2, 0.4, 0.4, 0.8]
        let layout = TapLayout(channelsPerBuffer: [2, 2], tap: 1..<2)
        deviceInput.withUnsafeMutableBytes { own in
            tapAudio.withUnsafeMutableBytes { tap in
                let cycle = AudioBufferList.allocate(maximumBuffers: 2)
                defer { free(cycle.unsafeMutablePointer) }
                cycle[0] = AudioBuffer(mNumberChannels: 2, mDataByteSize: UInt32(own.count), mData: own.baseAddress)
                cycle[1] = AudioBuffer(mNumberChannels: 2, mDataByteSize: UInt32(tap.count), mData: tap.baseAddress)
                c.check("tap cycle: the tap's buffer is read, not the device's input", matches(TapBuffers.mono(cycle, layout: layout), [0.3, 0.6]))

                // the cycle the review worried about: the tap's stream is missing
                let withoutTap = AudioBufferList.allocate(maximumBuffers: 1)
                defer { free(withoutTap.unsafeMutablePointer) }
                withoutTap[0] = cycle[0]
                c.check("tap cycle: without the tap's stream it is refused", TapBuffers.mono(withoutTap, layout: layout) == nil)

                cycle[1].mNumberChannels = 1
                c.check("tap cycle: another channel count is refused", TapBuffers.mono(cycle, layout: layout) == nil)
                cycle[1].mNumberChannels = 2
                cycle[1].mDataByteSize = 6
                c.check("tap cycle: a partial frame is refused", TapBuffers.mono(cycle, layout: layout) == nil)
                cycle[1].mDataByteSize = UInt32(tap.count)
                cycle[1].mData = nil
                c.check("tap cycle: a buffer with no data is refused", TapBuffers.mono(cycle, layout: layout) == nil)
            }
        }
        var left: [Float] = [0, 0]
        var right: [Float] = [0, 0]
        let planar = TapLayout(channelsPerBuffer: [1, 1], tap: 0..<2)
        left.withUnsafeMutableBytes { l in
            right.withUnsafeMutableBytes { r in
                let cycle = AudioBufferList.allocate(maximumBuffers: 2)
                defer { free(cycle.unsafeMutablePointer) }
                cycle[0] = AudioBuffer(mNumberChannels: 1, mDataByteSize: UInt32(l.count), mData: l.baseAddress)
                cycle[1] = AudioBuffer(mNumberChannels: 1, mDataByteSize: UInt32(r.count), mData: r.baseAddress)
                let mixed = TapBuffers.mono(cycle, layout: planar)
                c.check("tap cycle: one buffer per channel, digital silence seen", matches(mixed, [0, 0]) && mixed?.silent == true)
            }
        }
    }

    private static func checkMicBuffers(_ c: Checker) {
        /// A buffer of `frames` frames whose raw samples are written by `fill` into its first (or only) data buffer.
        func buffer<Sample>(_ common: AVAudioCommonFormat, channels: AVAudioChannelCount, interleaved: Bool,
                            frames: Int, of type: Sample.Type, fill: (UnsafeMutablePointer<Sample>) -> Void) -> AVAudioPCMBuffer? {
            guard let format = AVAudioFormat(commonFormat: common, sampleRate: 48_000, channels: channels, interleaved: interleaved),
                  let made = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(max(frames, 1))) else { return nil }
            made.frameLength = AVAudioFrameCount(frames)
            let list = UnsafeMutableAudioBufferListPointer(made.mutableAudioBufferList)
            guard let data = list.first?.mData else { return nil }
            fill(data.assumingMemoryBound(to: Sample.self))
            return made
        }
        func equal(_ got: [Float]?, _ expected: [Float]) -> Bool {
            guard let got, got.count == expected.count else { return false }
            return zip(got, expected).allSatisfy { abs($0 - $1) < 0.000_01 }
        }
        let planar = buffer(.pcmFormatFloat32, channels: 2, interleaved: false, frames: 3, of: Float.self) { p in
            p[0] = 0.1
            p[1] = .nan
            p[2] = -0.3
        }
        c.check("mic buffer: fixture (planar float)", planar != nil)
        if let planar { c.check("mic buffer: first channel, a non-number becomes 0", equal(MicBuffers.firstChannel(planar), [0.1, 0, -0.3])) }

        let interleaved = buffer(.pcmFormatFloat32, channels: 2, interleaved: true, frames: 2, of: Float.self) { p in
            p[0] = 0.1
            p[1] = 0.9
            p[2] = 0.2
            p[3] = 0.9
        }
        c.check("mic buffer: fixture (interleaved float)", interleaved != nil)
        if let interleaved { c.check("mic buffer: first channel of interleaved frames", equal(MicBuffers.firstChannel(interleaved), [0.1, 0.2])) }

        let integers = buffer(.pcmFormatInt16, channels: 1, interleaved: false, frames: 2, of: Int16.self) { p in
            p[0] = 16_384
            p[1] = -32_768
        }
        c.check("mic buffer: fixture (16-bit)", integers != nil)
        if let integers { c.check("mic buffer: 16-bit samples scaled", equal(MicBuffers.firstChannel(integers), [0.5, -1])) }

        let empty = buffer(.pcmFormatFloat32, channels: 1, interleaved: false, frames: 0, of: Float.self) { _ in }
        c.check("mic buffer: fixture (empty)", empty != nil)
        if let empty { c.check("mic buffer: an empty buffer is nothing", MicBuffers.firstChannel(empty) == nil) }
    }

    // MARK: diagnostics queue, file-exists errors

    private static func checkDiagnostics(_ c: Checker) {
        var queue = DropOldestQueue<Int>(limit: 3)
        for value in 1...5 { queue.push(value) }
        c.check("log queue: bounded, oldest dropped", queue.count == 3 && queue.dropped == 2 && queue.pop() == 3)
        c.check("log queue: drops are counted once", queue.takeDropped() == 2 && queue.takeDropped() == 0)
        c.check("log queue: empties in order", queue.pop() == 4 && queue.pop() == 5 && queue.pop() == nil && queue.isEmpty)

        c.check("lock: one name per part", PartLock.fileName(part: 0) == ".permagent-audiocap.part0.lock"
            && PartLock.fileName(part: 12) == ".permagent-audiocap.part12.lock")
        c.check("lock: recorded pid", PartLock.parsePID("4321\n") == 4_321 && PartLock.parsePID("") == nil
            && PartLock.parsePID("abc") == nil && PartLock.parsePID("-5") == nil && PartLock.parsePID("0") == nil)
        c.check("lock: a live owner keeps it", !PartLock.ownerIsGone(recorded: 77, own: 50, isAlive: { $0 == 77 }))
        c.check("lock: a dead owner's lock may be taken over", PartLock.ownerIsGone(recorded: 77, own: 50, isAlive: { _ in false }))
        c.check("lock: no recorded owner, or our own pid reused", PartLock.ownerIsGone(recorded: nil, own: 50, isAlive: { _ in true })
            && PartLock.ownerIsGone(recorded: 50, own: 50, isAlive: { _ in true }))

        c.check("exists: AVFoundation's code is the one looked for",
                AVError.Code.fileAlreadyExists.rawValue == -11_823 && AVFoundationErrorDomain == "AVFoundationErrorDomain")
        c.check("exists: AVFoundation", FileExists.isCause(NSError(domain: AVFoundationErrorDomain, code: AVError.Code.fileAlreadyExists.rawValue)))
        c.check("exists: Cocoa", FileExists.isCause(NSError(domain: NSCocoaErrorDomain, code: NSFileWriteFileExistsError)))
        let posix = NSError(domain: NSPOSIXErrorDomain, code: Int(EEXIST))
        c.check("exists: POSIX underneath another error",
                FileExists.isCause(NSError(domain: AVFoundationErrorDomain, code: -11_800, userInfo: [NSUnderlyingErrorKey: posix])))
        c.check("exists: an encoder failure is not", !FileExists.isCause(NSError(domain: AVFoundationErrorDomain, code: -11_800)))
        c.check("exists: a full disk is not", !FileExists.isCause(NSError(domain: NSPOSIXErrorDomain, code: Int(ENOSPC))))
        c.check("exists: no error is not", !FileExists.isCause(nil))
    }

    // MARK: which processes a tap may hear

    private static func checkScope(_ c: Checker) {
        let source = "ai.permagent.record-practice-20261007"
        c.check("scope: exact bundle id", matchesIncludedApplication(bundleID: source, processID: 12, requested: source,
                                                                    parent: 34, excludedBundle: "ai.permagent.desktop"))
        c.check("scope: no prefix match", !matchesIncludedApplication(bundleID: source + ".other", processID: 12,
                                                                     requested: source, parent: 34, excludedBundle: nil))
        c.check("scope: never the parent", !matchesIncludedApplication(bundleID: source, processID: 34, requested: source,
                                                                      parent: 34, excludedBundle: nil))
        c.check("scope: never the excluded app", !matchesIncludedApplication(bundleID: source, processID: 12, requested: source,
                                                                            parent: 34, excludedBundle: source))

        let rootPath = "/Applications/Scope Test.app"
        let roots = [ScopedApplicationRoot(processID: 100, bundlePath: rootPath)]
        let helperPath = rootPath + "/Contents/Frameworks/Helper.app/Contents/MacOS/Helper"
        let processes: [Int32: ScopedProcess] = [
            101: ScopedProcess(parent: 100, executablePath: helperPath),
            102: ScopedProcess(parent: 101, executablePath: helperPath),
            103: ScopedProcess(parent: 999, executablePath: helperPath),
            104: ScopedProcess(parent: 100, executablePath: "/Applications/Other.app/Contents/MacOS/Helper"),
            105: ScopedProcess(parent: 100, executablePath: rootPath + ".other/Contents/MacOS/Helper"),
            106: ScopedProcess(parent: 107, executablePath: helperPath),
            107: ScopedProcess(parent: 106, executablePath: helperPath),
            108: ScopedProcess(parent: 104, executablePath: helperPath),
        ]
        func owner(_ pid: Int32, bundle: String = "test.app.helper", excluded: String? = nil) -> Int32? {
            selectedApplicationOwner(processID: pid, bundleID: bundle, roots: roots, parent: 34,
                                     excludedBundle: excluded, process: { processes[$0] })
        }
        c.check("scope: the app itself", owner(100, bundle: "test.app") == 100)
        c.check("scope: direct and nested helpers", owner(101) == 100 && owner(102) == 100)
        c.check("scope: same executable, unrelated ancestry", owner(103) == nil)
        c.check("scope: child outside the app, and a prefix collision", owner(104) == nil && owner(105) == nil)
        c.check("scope: a cycle, and an outside intermediary", owner(106) == nil && owner(108) == nil)
        c.check("scope: an absent process, and the capturing parent", owner(109) == nil && owner(34) == nil)
        c.check("scope: excluded bundle id", owner(101, excluded: "test.app.helper") == nil)
        c.check("scope: no root, no helper", selectedApplicationOwner(processID: 101, bundleID: "test.app.helper", roots: [],
                                                                     parent: 34, excludedBundle: nil, process: { processes[$0] }) == nil)

        // an executable symlink that leaves the bundle is not the bundle's
        let testDir = FileManager.default.temporaryDirectory.appendingPathComponent("permagent-audiocap-selftest-" + UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: testDir) }
        let contents = testDir.appendingPathComponent("Scope.app/Contents")
        let outside = testDir.appendingPathComponent("outside")
        let escape = contents.appendingPathComponent("escaped-helper")
        do {
            try FileManager.default.createDirectory(at: contents, withIntermediateDirectories: true)
            try Data([0]).write(to: outside)
            try FileManager.default.createSymbolicLink(at: escape, withDestinationURL: outside)
            c.check("scope: symlink escape refused",
                    !executableBelongsToApplication(escape.path, bundlePath: contents.deletingLastPathComponent().path))
            let inside = contents.appendingPathComponent("MacOS")
            try FileManager.default.createDirectory(at: inside, withIntermediateDirectories: true)
            try Data([0]).write(to: inside.appendingPathComponent("tool"))
            c.check("scope: executable inside the bundle accepted",
                    executableBelongsToApplication(inside.appendingPathComponent("tool").path,
                                                   bundlePath: contents.deletingLastPathComponent().path))
        } catch {
            c.check("scope: temporary folder for the symlink check", false)
        }

        // Permagent's own processes: helper 50, app 34
        let parents: [Int32: Int32] = [60: 34, 61: 60, 70: 1, 80: 81, 81: 80]
        func own(_ pid: Int32, bundle: String = "", parent: Int32 = 34) -> Bool {
            ScopeResolver.isOwn(pid: pid, bundleID: bundle, helper: 50, parent: parent,
                                excludedBundle: "ai.permagent.desktop", parentOf: { parents[$0] })
        }
        c.check("own: the helper and the app", own(50) && own(34))
        c.check("own: children and grandchildren of the app", own(60) && own(61))
        c.check("own: a launchd child is not ours", !own(70))
        c.check("own: a cycle ends", !own(80))
        c.check("own: the app's bundle id", own(70, bundle: "ai.permagent.desktop"))
        c.check("own: an orphaned helper does not claim launchd's children", !own(70, parent: 1))

        let audio = [
            AudioProcessInfo(object: 14, pid: 90, bundleID: "ai.permagent.desktop"),
            AudioProcessInfo(object: 10, pid: 50, bundleID: ""),
            AudioProcessInfo(object: 11, pid: 34, bundleID: "ai.permagent.desktop"),
            AudioProcessInfo(object: 12, pid: 61, bundleID: "com.apple.WebKit.GPU"),
            AudioProcessInfo(object: 13, pid: 70, bundleID: "com.apple.Music"),
        ]
        c.check("global: everything of ours is left out, nothing else",
                ScopeResolver.global(processes: audio, helper: 50, parent: 34, excludedBundle: "ai.permagent.desktop",
                                     parentOf: { parents[$0] }) == .global(exclude: [10, 11, 12, 14]))
        c.check("global: nothing of ours playing is still a global tap",
                ScopeResolver.global(processes: [audio[4]], helper: 50, parent: 34, excludedBundle: nil,
                                     parentOf: { parents[$0] }) == .global(exclude: []))

        let callApp = [
            AudioProcessInfo(object: 21, pid: 101, bundleID: "test.app.helper"),
            AudioProcessInfo(object: 20, pid: 100, bundleID: "test.app"),
            AudioProcessInfo(object: 22, pid: 103, bundleID: "test.app.helper"),
            AudioProcessInfo(object: 23, pid: 34, bundleID: "ai.permagent.desktop"),
            AudioProcessInfo(object: 24, pid: 70, bundleID: "com.apple.Music"),
        ]
        c.check("application: the app and its verified helpers only",
                ScopeResolver.application(processes: callApp, roots: roots, helper: 50, parent: 34,
                                          excludedBundle: "ai.permagent.desktop", process: { processes[$0] })
                    == .application(include: [20, 21]))
        c.check("application: app not running records nothing",
                ScopeResolver.application(processes: callApp, roots: [], helper: 50, parent: 34,
                                          excludedBundle: "ai.permagent.desktop", process: { processes[$0] }) == .unresolved)
        c.check("application: no audio process of the app records nothing",
                ScopeResolver.application(processes: [callApp[4]], roots: roots, helper: 50, parent: 34,
                                          excludedBundle: nil, process: { processes[$0] }) == .unresolved)
        c.check("application: the helper itself is never included",
                ScopeResolver.application(processes: [callApp[0]], roots: roots, helper: 101, parent: 34,
                                          excludedBundle: nil, process: { processes[$0] }) == .unresolved)
    }
}
