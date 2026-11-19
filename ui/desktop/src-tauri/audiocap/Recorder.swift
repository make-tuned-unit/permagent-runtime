// Recorder.swift — puts the pieces together: two tracks, their sources, the meeting clock,
// the commands on stdin, and a clean end whichever way the recording stops.
//
// Threads. Each Track, the Mic and the SystemTap keep their own serial queue; audio goes
// from a source's audio thread straight to its track. This `work` queue only handles
// commands, timers and stopping, so none of that waits on an encoder, on a device that is
// slow to start, or on a permission prompt. stdout and stderr each have their own writer
// thread and a bounded backlog (Output.swift), so a reader that stops reading stalls nothing.

import AVFoundation
import Darwin
import Foundation

final class Recorder {
    private let args: Args
    private let directory: URL
    private let parentPID: Int32
    private let output = Output()
    private let work = DispatchQueue(label: "ai.permagent.audiocap.work")
    private var timebase = mach_timebase_info_data_t(numer: 1, denom: 1)
    /// Replaced with the real clock the moment `ready` is sent; read-only after that.
    private var clock = MeetingClock(originHost: 0, startOffsetMs: 0, numer: 1, denom: 1)
    private var me: Track?
    private var them: Track?
    private var mic: Mic?
    /// The SystemTap, held untyped because the class only exists on macOS 14.4 and later.
    private var tapBox: AnyObject?
    private var paused = false
    private var stopping = false
    private var timers: [DispatchSourceTimer] = []
    private var signalSources: [DispatchSourceSignal] = []
    private var activity: NSObjectProtocol?
    private var healthTicks = 0
    /// The disk fell under `DiskGuard.floorBytes`: the files were finished and no more are written.
    private var diskLow = false
    private var sleepWatch = SleepWatch()

    init(args: Args) {
        self.args = args
        self.directory = URL(fileURLWithPath: args.outDir ?? ".", isDirectory: true)
        self.parentPID = args.parentPID ?? getppid()
    }

    /// `--list-source-scope`: prints which processes an application-scoped capture would
    /// include and exits. No tap is created and no permission is asked for.
    static func listSourceScope(_ args: Args) -> Int32 {
        guard #available(macOS 14.4, *) else {
            die("unsupported-os", "system audio capture needs macOS 14.4 or newer", .unsupportedOS)
        }
        let config = SystemTap.Config(helperPID: getpid(), parentPID: args.parentPID ?? getppid(),
                                      excludeBundleID: args.excludeBundleID, includeBundleID: args.includeBundleID)
        let selected = SystemTap.listScope(config: config)
        Log.line("SCOPE_ONLY \(Wire.scopedSourceMarker) selected=\(selected); no tap created")
        if selected == 0 {
            die("source", "no running audio process of \(args.includeBundleID ?? "") could be verified", .failure)
        }
        Log.drain()
        return ExitCode.ok.rawValue
    }

    /// `--probe-system-audio`: one JSON line on stdout, then exit. See Probe.swift for what
    /// the answer does and does not mean (unverified until a real run).
    static func probeSystemAudio() -> Int32 {
        guard #available(macOS 14.4, *) else {
            print(Message.probe(systemAudio: "error", detail: "unsupported-os"))
            return ExitCode.unsupportedOS.rawValue
        }
        let result = SystemAudioProbe.run()
        print(Message.probe(systemAudio: result.verdict.rawValue, detail: result.detail))
        Log.drain()
        return result.verdict == .error ? ExitCode.failure.rawValue : ExitCode.ok.rawValue
    }

    // MARK: start

    /// Everything that can fail for good fails here, before `ready`.
    func run() {
        do {
            // a folder this helper has to create is private to the user; one the shell made is left as it is
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true,
                                                    attributes: [.posixPermissions: 0o700])
        } catch {
            die("write", "the output folder could not be created: \(describe(error))", .failure)
        }
        // one helper per folder and part: held until this process exits, however it exits
        do {
            try PartLockFile.acquire(directory: directory, part: args.part)
        } catch PartLockError.held {
            die("exists", "another recorder is already writing part \(args.part) in this folder (\(PartLock.fileName(part: args.part)))", .failure)
        } catch {
            die("write", "the part lock \(PartLock.fileName(part: args.part)) could not be taken in the output folder", .failure)
        }
        let suffix = args.part == 0 ? "" : ".\(args.part)"
        if args.sides.hasMic {
            me = Track(name: "me", fileName: "me\(suffix).m4a", directory: directory,
                       startOffsetMs: args.startMs, output: output, holdMs: MicChannelPicker.patienceMs)
        }
        if args.sides.hasSystem {
            them = Track(name: "them", fileName: "them\(suffix).m4a", directory: directory,
                         startOffsetMs: args.startMs, output: output, lateChannels: 2)
        }
        var opened: [Track] = []
        for track in [me, them].compactMap({ $0 }) {
            do {
                try track.open()
                opened.append(track)
            } catch TrackError.exists(let file) {
                opened.forEach { $0.discard() }
                die("exists", "\(file) is already in the output folder; retained audio is never overwritten (a restart must pass --part and --start-ms)", .failure)
            } catch {
                opened.forEach { $0.discard() }
                die("write", "no audio file could be started for \(track.fileName)", .failure)
            }
        }

        var micStatus = AVAuthorizationStatus.authorized
        if args.sides.hasMic {
            micStatus = AVCaptureDevice.authorizationStatus(for: .audio)
            if args.sides == .mic, micStatus == .denied || micStatus == .restricted {
                opened.forEach { $0.discard() }
                die("permission", "microphone access is not allowed for Permagent (System Settings, Privacy & Security, Microphone); nothing was recorded", .permission)
            }
        }

        // an hour-long call with no typing must not idle the Mac to sleep or throttle our timers
        activity = ProcessInfo.processInfo.beginActivity(options: [.userInitiated, .idleSystemSleepDisabled],
                                                         reason: "Recording a meeting")

        mach_timebase_info(&timebase)
        // meeting time starts here
        let origin = mach_absolute_time()
        let wallClockMs = Int64((Date().timeIntervalSince1970 * 1000).rounded())
        clock = MeetingClock(originHost: origin, startOffsetMs: args.startMs,
                             numer: timebase.numer, denom: timebase.denom)
        output.start(onBroken: { [weak self] in self?.requestStop(reason: "stdout was closed") })
        output.send(Message.ready(tracks: args.sides.tracks,
                                  hostTimeNs: MeetingClock.nanos(ticks: origin, numer: timebase.numer, denom: timebase.denom),
                                  wallClockMs: wallClockMs))
        if args.part > 0 { output.send(Message.part(n: args.part, ms: args.startMs)) }
        Log.line("READY \(Wire.protocolMarker) sides=\(args.sides.rawValue) part=\(args.part) startMs=\(args.startMs)")

        installSignalHandlers()
        startCommandReader()
        work.async { [self] in
            startSources(micStatus: micStatus)
            startTimers()
        }
    }

    private func startSources(micStatus: AVAuthorizationStatus) {
        if args.sides.hasMic, let me {
            let mic = Mic(clock: clock, uid: args.micDevice,
                          onBuffer: { samples, rate, heardMs in me.append(samples, rate: rate, heardMs: heardMs) },
                          onEvent: { [weak self] event in self?.micEvent(event) })
            self.mic = mic
            switch micStatus {
            case .authorized:
                mic.start()
            case .notDetermined:
                // the system asks; the other side keeps recording meanwhile
                Log.info("asking for microphone access")
                AVCaptureDevice.requestAccess(for: .audio) { [weak self] granted in
                    self?.work.async { self?.micAccessAnswered(granted) }
                }
            default:
                micRefused()
            }
        }
        if args.sides.hasSystem, let them {
            if #available(macOS 14.4, *) {
                let config = SystemTap.Config(helperPID: getpid(), parentPID: parentPID,
                                              excludeBundleID: args.excludeBundleID,
                                              includeBundleID: args.includeBundleID)
                let tap = SystemTap(config: config, clock: clock,
                                    onBuffer: { channels, rate, heardMs in them.append(channels: channels, rate: rate, heardMs: heardMs) },
                                    onEvent: { [weak self] event in self?.tapEvent(event) })
                tapBox = tap
                tap.start()
            }
        }
    }

    private func micAccessAnswered(_ granted: Bool) {
        guard !stopping else { return }
        if granted {
            Log.info("microphone access granted")
            mic?.start()
        } else {
            micRefused()
        }
    }

    private func micRefused() {
        Log.warn("microphone access is not allowed for Permagent (System Settings, Privacy & Security, Microphone)")
        output.send(Message.warn(code: "no-mic", detail: "permission"))
        if args.sides == .mic {
            // nothing was recorded: the file of silence written while the system was asking is not kept
            me?.discard()
            finish(reason: "microphone access refused", code: .permission,
                   fatal: ("permission", "microphone access was refused; with --sides mic there is nothing to record"))
        }
    }

    // MARK: source events (called on the source's own queue)

    private func nowMeetingMs() -> Int64 {
        clock.meetingMs(partMs: clock.partMs(host: mach_absolute_time()))
    }

    private func micEvent(_ event: Mic.Event) {
        switch event {
        case .interrupted(let reason):
            me?.resync()
            Log.info("microphone interrupted (\(reason))")
        case .running(let rate, let device, let previousRate):
            Log.info("microphone running: \(device), \(Int(rate)) Hz")
            if let previousRate, previousRate != rate {
                output.send(Message.warn(code: "rate-changed", track: "me", ms: nowMeetingMs()))
            }
        case .unavailable(let detail):
            output.send(Message.warn(code: "no-mic", detail: detail))
        case .gone:
            output.send(Message.warn(code: "mic-gone"))
        }
    }

    @available(macOS 14.4, *)
    private func tapEvent(_ event: SystemTap.Event) {
        switch event {
        case .interrupted(let reason, let quiet):
            them?.resync(reportGap: !quiet)
            Log.info("system audio interrupted (\(reason))")
        case .running(let rate, let previousRate):
            if let previousRate, previousRate != rate {
                output.send(Message.warn(code: "rate-changed", track: "them", ms: nowMeetingMs()))
            }
        case .unavailable(let detail):
            Log.warn("no system audio (\(detail)); the recording carries on with what is available")
            output.send(Message.warn(code: "no-system-audio", detail: detail))
        case .runningAgain:
            Log.info("the system audio tap is delivering again")
            output.send(Message.warn(code: "no-system-audio", detail: "running"))
        case .cleared:
            Log.info("system audio is being heard: the silence hint no longer applies")
            output.send(Message.warn(code: "no-system-audio", detail: "cleared"))
        }
    }

    // MARK: timers, commands, signals

    private func startTimers() {
        let level = DispatchSource.makeTimerSource(queue: work)
        level.schedule(deadline: .now() + 0.1, repeating: 0.1, leeway: .milliseconds(10))
        level.setEventHandler { [weak self] in
            guard let self, !self.stopping else { return }
            // a paused or absent track reads 0
            self.output.send(Message.level(me: self.me?.takeLevel() ?? 0, them: self.them?.takeLevel() ?? 0), kind: .level)
        }
        level.resume()

        let health = DispatchSource.makeTimerSource(queue: work)
        health.schedule(deadline: .now() + 1, repeating: 1)
        health.setEventHandler { [weak self] in self?.health() }
        health.resume()
        timers = [level, health]
    }

    private func health() {
        guard !stopping else { return }
        // the shell died without telling us: finish the files rather than record into the void
        if getppid() != parentPID || (kill(parentPID, 0) != 0 && errno == ESRCH) {
            finish(reason: "the parent process is gone")
            return
        }
        // meeting time is awake time: a sleep in the middle is reported, with how long it lasted
        let awakeMs = Double(MeetingClock.nanos(ticks: mach_absolute_time(), numer: timebase.numer, denom: timebase.denom)) / 1_000_000
        let continuousMs = Double(MeetingClock.nanos(ticks: mach_continuous_time(), numer: timebase.numer, denom: timebase.denom)) / 1_000_000
        if let sleptMs = sleepWatch.check(awakeMs: awakeMs, continuousMs: continuousMs) {
            Log.info("the Mac slept for \(Int(sleptMs)) ms; meeting time did not advance meanwhile")
            output.send(Message.warn(code: "gap", ms: nowMeetingMs(), detail: "sleep", durationMs: Int64(sleptMs.rounded())))
        }
        let nowMs = clock.partMs(host: mach_absolute_time())
        mic?.tick(nowMs: nowMs)
        if #available(macOS 14.4, *), let tap = tapBox as? SystemTap { tap.tick(nowMs: nowMs) }
        // a side with no audio arriving still has its silence written as time passes
        me?.keepUp(nowMs: nowMs)
        them?.keepUp(nowMs: nowMs)
        healthTicks += 1
        // lossless files are large: finish them cleanly while there is still room (DiskGuard)
        if healthTicks % DiskGuard.checkEveryTicks == 0, !diskLow,
           DiskGuard.shouldStop(freeBytes: DiskGuard.freeBytes(at: args.outDir ?? ".")) {
            diskLow = true
            Log.warn("the disk is nearly full (under \(DiskGuard.floorBytes / 1_048_576) MiB free): the audio files are finished here and no more audio is kept; the transcript carries on")
            me?.stopForDisk()
            them?.stopForDisk()
        }
        if healthTicks % 30 == 0 {
            me?.logCounts()
            them?.logCounts()
        }
    }

    private func installSignalHandlers() {
        // SIGHUP too: a closed terminal must finish the files, not abandon them
        for number in [SIGINT, SIGTERM, SIGHUP] {
            signal(number, SIG_IGN)
            let source = DispatchSource.makeSignalSource(signal: number, queue: work)
            source.setEventHandler { [weak self] in self?.finish(reason: "signal \(number)") }
            source.resume()
            signalSources.append(source)
        }
    }

    /// End of input is NOT a stop: a shell that never opened a pipe would otherwise end the
    /// recording at once. A dead shell is noticed by the parent watcher, a closed stdout or a signal.
    private func startCommandReader() {
        Thread.detachNewThread { [weak self] in
            while let line = readLine(strippingNewline: true) {
                guard !line.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { continue }
                let command = Command.parse(line)
                self?.work.async { self?.handle(command) }
            }
            Log.info("stdin closed: no more commands will be read")
        }
    }

    private func handle(_ command: Command?) {
        guard !stopping else { return }
        guard let command else {
            // never echoed: a line that is not a command is not ours to repeat
            Log.warn("a line on stdin that is not a command was ignored")
            return
        }
        switch command {
        case .pause:
            guard !paused else { return }
            paused = true
            me?.setPaused(true)
            them?.setPaused(true)
            Log.info("paused")
        case .resume:
            guard paused else { return }
            paused = false
            me?.setPaused(false)
            them?.setPaused(false)
            Log.info("resumed")
        case .stop:
            finish(reason: "stop command")
        case .mic(let uid):
            guard let mic else {
                Log.warn("mic was ignored: this recording has no microphone side")
                return
            }
            mic.select(uid: uid)
        }
    }

    // MARK: stop

    private func requestStop(reason: String) {
        work.async { [weak self] in self?.finish(reason: reason) }
    }

    /// Stops the sources, pads both files to the same end, finishes them, says `stopped`, exits.
    private func finish(reason: String, code: ExitCode = .ok, fatal: (kind: String, message: String)? = nil) {
        guard !stopping else { return }
        stopping = true
        // Armed before anything else, logging included: whatever below hangs (an encoder, a
        // device, a reader that is gone), the helper is out within a minute.
        DispatchQueue.global().asyncAfter(deadline: .now() + 60) {
            die("write", "finishing the files timed out; the fragments already written are on disk", .unfinished)
        }
        Log.info("stopping: \(reason)")
        timers.forEach { $0.cancel() }
        mic?.stop(timeout: 3)
        if #available(macOS 14.4, *), let tap = tapBox as? SystemTap { tap.stop(timeout: 3) }

        var endMs = clock.partMs(host: mach_absolute_time())
        let meEnd = me?.settle()
        let themEnd = them?.settle()
        endMs = max(endMs, meEnd?.endMs ?? 0, themEnd?.endMs ?? 0)
        var files: [(track: String, file: String)] = []
        var complete = true
        for track in [me, them].compactMap({ $0 }) {
            if track.finish(padToMs: endMs) {
                files.append((track: track.name, file: track.fileName))
            } else {
                complete = false
            }
        }
        output.send(Message.stopped(durationMs: clock.meetingMs(partMs: endMs), files: files,
                                    capturedMe: meEnd?.captured ?? false, capturedThem: themEnd?.captured ?? false,
                                    overRange: (me: me?.overRangeCount() ?? 0, them: them?.overRangeCount() ?? 0)))
        output.close(timeout: 3)
        if let fatal { die(fatal.kind, fatal.message, code) }
        if !complete {
            die("write", "at least one file did not finish cleanly; what its fragments hold is on disk", .unfinished)
        }
        Log.drain()
        exit(ExitCode.ok.rawValue)
    }
}
