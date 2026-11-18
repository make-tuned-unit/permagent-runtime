// SystemTap.swift — the computer's sound (the other side of the call) through a Core Audio process tap.
//
// macOS 14.4+. A tap on its own never runs, so it sits inside a private aggregate device
// whose main sub-device is the current default output: that device supplies the clock, the
// tap is drift-compensated against it, nothing shows up in Sound settings and no other app
// can see it. Tap auto-start is off: with it on, IO only runs while something is playing,
// and the meeting clock needs a steady stream of (silent) buffers too.
//
// The shape of this setup, and the two failures it is built around, come from the yogurt
// recorder (MIT, © 2026 Frigade; see THIRD_PARTY_NOTICES.md):
//   - the buffers arrive at the aggregate device's rate. With a Bluetooth headset's
//     microphone on, the output runs at 16 kHz while the tap's own format can still say 48:
//     the device's nominal rate is used, and Track's RateEstimator checks even that against
//     what really arrives;
//   - the tap's stream comes after any input streams the output device has, so the tap's
//     buffers are taken from the END of the IOProc's input list.
//
// WHICH PROCESSES. One resolver (`resolveScope`) decides, on every build and every time the
// list of audio processes changes:
//   - normally: everything except Permagent's own processes (ScopeResolver.isOwn);
//   - with `--include-bundle-id`: only that application and the helper processes verified
//     as its own (ancestry AND executable inside the app bundle). If none can be verified
//     there is NO tap: never a global one, never an empty mixdown.
// A tap's process list is fixed when it is created, so a change in the resolved set means
// a rebuild.

import AVFoundation
import AppKit
import CoreAudio
import Darwin
import Foundation

/// Parent pid and executable path of a live process, or nil when it is gone.
func readScopedProcess(_ pid: Int32) -> ScopedProcess? {
    var info = proc_bsdinfo()
    let infoSize = Int32(MemoryLayout<proc_bsdinfo>.size)
    guard proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, infoSize) == infoSize else { return nil }
    var path = [CChar](repeating: 0, count: 4096)
    let length = path.withUnsafeMutableBufferPointer { buffer in
        proc_pidpath(pid, buffer.baseAddress, UInt32(buffer.count))
    }
    guard length > 0 else { return nil }
    return ScopedProcess(parent: Int32(info.pbi_ppid), executablePath: String(cString: path))
}

@available(macOS 14.4, *)
extension HAL {
    /// Every process Core Audio knows as an audio client.
    static func audioProcesses() -> [AudioProcessInfo] {
        objectIDs(system, kAudioHardwarePropertyProcessObjectList).compactMap { object -> AudioProcessInfo? in
            var pid: pid_t = -1
            guard read(object, kAudioProcessPropertyPID, into: &pid), pid > 0 else { return nil }
            return AudioProcessInfo(object: object, pid: pid, bundleID: string(object, kAudioProcessPropertyBundleID) ?? "")
        }
    }

    /// The process object for a pid, which exists as soon as that process is an audio client.
    static func processObject(forPID pid: pid_t) -> AudioObjectID? {
        var propertyAddress = address(kAudioHardwarePropertyTranslatePIDToProcessObject)
        var qualifier = pid
        var object = unknown
        var size = UInt32(MemoryLayout<AudioObjectID>.size)
        let status = AudioObjectGetPropertyData(system, &propertyAddress, UInt32(MemoryLayout<pid_t>.size),
                                                &qualifier, &size, &object)
        guard status == noErr, object != unknown else { return nil }
        return object
    }

    static func isRunningOutput(_ object: AudioObjectID) -> Bool {
        var running: UInt32 = 0
        return read(object, kAudioProcessPropertyIsRunningOutput, into: &running) && running != 0
    }
}

enum TapBuffers {
    /// The tap's audio out of an IOProc input list, as one channel. nil when the list does
    /// not look like the format the tap was built with (a stale format is dropped, not read).
    static func mono(_ list: UnsafeMutableAudioBufferListPointer, tapChannels: Int) -> (samples: [Float], silent: Bool)? {
        let channelCounts = list.map { Int($0.mNumberChannels) }
        guard let range = Downmix.tapBuffers(channelsPerBuffer: channelCounts, tapChannels: tapChannels) else { return nil }
        var parts: [(samples: UnsafeBufferPointer<Float>, channels: Int)] = []
        parts.reserveCapacity(range.count)
        for index in range {
            let buffer = list[index]
            let channels = Int(buffer.mNumberChannels)
            let bytes = Int(buffer.mDataByteSize)
            guard let data = buffer.mData, channels > 0, bytes > 0,
                  bytes % (MemoryLayout<Float>.size * channels) == 0 else { return nil }
            let samples = UnsafeBufferPointer(start: data.assumingMemoryBound(to: Float.self),
                                              count: bytes / MemoryLayout<Float>.size)
            parts.append((samples, channels))
        }
        return Downmix.mono(parts)
    }
}

@available(macOS 14.4, *)
final class SystemTap {
    struct Config {
        let helperPID: Int32
        let parentPID: Int32
        let excludeBundleID: String?
        let includeBundleID: String?
    }

    enum Event {
        /// Capture stopped for a rebuild: the time until `running` is silence in the file.
        case interrupted(reason: String)
        case running(rate: Double, previousRate: Double?)
        /// No system audio is being captured (or, for "silent", none has been heard). Detail says why.
        case unavailable(detail: String)
    }

    private enum Outcome {
        case running
        case failed(String)
    }

    private let config: Config
    private let clock: MeetingClock
    private let queue = DispatchQueue(label: "ai.permagent.audiocap.tap")
    private let monitor = SourceMonitor()
    /// (mono samples, sample rate, part ms heard). Called on the IO thread.
    private let onBuffer: ([Float], Double, Double) -> Void
    /// Called on the tap's own queue.
    private let onEvent: (Event) -> Void

    private var tapID = HAL.unknown
    private var aggregateID = HAL.unknown
    private var ioProc: AudioDeviceIOProcID?
    private var deviceListeners: [PropertyListener] = []
    private var systemListeners: [PropertyListener] = []
    private var scope: TapScope?
    private var rate: Double = 0
    private var lastRate: Double?
    private var tapFormatRate: Double = 0
    private var tapChannels = 0
    private var outputUID: String?
    private var running = false
    private var stopped = false
    private var failures = 0
    private var reportedUnavailable: String?
    private var pending: DispatchWorkItem?
    private var pendingScope: DispatchWorkItem?
    private var builtAtMs: Double = 0
    private var lastWatchdogMs: Double = -.infinity
    /// A non-zero sample has been captured at some point: the permission is proven for this run.
    private var audible = false
    private var silence = SilenceWatch()

    init(config: Config, clock: MeetingClock,
         onBuffer: @escaping ([Float], Double, Double) -> Void,
         onEvent: @escaping (Event) -> Void) {
        self.config = config
        self.clock = clock
        self.onBuffer = onBuffer
        self.onEvent = onEvent
    }

    // MARK: called by the recorder

    /// Creating the tap is what makes macOS ask for "System Audio Recording" the first time,
    /// and that call may not return until the person answers. Everything here therefore runs
    /// on the tap's own queue, so the microphone, the clock and the commands never wait on it.
    func start() {
        queue.async { [self] in
            guard !stopped else { return }
            watchSystem(kAudioHardwarePropertyDefaultOutputDevice) { [weak self] in self?.defaultOutputChanged() }
            watchSystem(kAudioHardwarePropertyDevices) { [weak self] in self?.devicesChanged() }
            watchSystem(kAudioHardwarePropertyProcessObjectList) { [weak self] in self?.processesChanged() }
            rebuild(reason: "start")
        }
    }

    /// Once a second, from the recorder's health timer.
    func tick(nowMs: Double) {
        queue.async { [self] in
            guard !stopped, running else { return }
            let seen = monitor.snapshot()
            let quietMs = nowMs - max(seen.lastArrivalMs, builtAtMs)
            if quietMs > 3_000 {
                guard nowMs - lastWatchdogMs > 10_000 else { return }
                lastWatchdogMs = nowMs
                Log.warn("system audio delivered nothing for \(Int(quietMs)) ms (\(seen.rejected) buffers refused): building the tap again")
                schedule(reason: "stalled", after: 0)
                return
            }
            if seen.everHeard {
                if !audible {
                    audible = true
                    Log.info("system audio is arriving (non-zero samples captured)")
                }
                return
            }
            guard !audible else { return }
            if silence.check(nowMs: nowMs, silentSinceMs: seen.silentSinceMs, tappedProcessPlaying: tappedProcessPlaying()) {
                Log.warn("system audio has been exact digital silence for \(Int(SilenceWatch.thresholdMs / 1000)) s while another app is playing: System Audio Recording may not be allowed for Permagent (or that app is playing silence)")
                onEvent(.unavailable(detail: "silent"))
            }
        }
    }

    func stop(timeout: Double) {
        let done = DispatchSemaphore(value: 0)
        queue.async { [self] in
            stopped = true
            pending?.cancel()
            pendingScope?.cancel()
            for listener in systemListeners { listener.remove(from: queue) }
            systemListeners.removeAll()
            teardown()
            done.signal()
        }
        if done.wait(timeout: .now() + timeout) == .timedOut {
            Log.warn("the system audio tap is still busy (a permission prompt may be open); leaving it to process exit")
        }
    }

    // MARK: scope

    static func resolveScope(config: Config, report: Bool) -> TapScope {
        var processes = HAL.audioProcesses()
        // this helper is named explicitly, so the resolved set does not change (and force a
        // rebuild) the moment Core Audio lists it
        if !processes.contains(where: { $0.pid == config.helperPID }),
           let own = HAL.processObject(forPID: config.helperPID) {
            processes.append(AudioProcessInfo(object: own, pid: config.helperPID, bundleID: ""))
        }
        guard let requested = config.includeBundleID else {
            return ScopeResolver.global(processes: processes, helper: config.helperPID, parent: config.parentPID,
                                        excludedBundle: config.excludeBundleID,
                                        parentOf: { readScopedProcess($0)?.parent })
        }
        let roots = NSRunningApplication.runningApplications(withBundleIdentifier: requested)
            .filter {
                matchesIncludedApplication(bundleID: $0.bundleIdentifier ?? "", processID: $0.processIdentifier,
                                           requested: requested, parent: config.parentPID,
                                           excludedBundle: config.excludeBundleID)
            }
            .map { ScopedApplicationRoot(processID: $0.processIdentifier, bundlePath: $0.bundleURL?.path) }
        if report {
            let owners = ScopeResolver.owners(processes: processes, roots: roots, helper: config.helperPID,
                                              parent: config.parentPID, excludedBundle: config.excludeBundleID,
                                              process: readScopedProcess)
            for entry in owners {
                // no window titles, executable paths or audio contents in diagnostics
                let row = #"{"bundleId":\#(JSONText.quote(entry.process.bundleID)),"ownerPid":\#(entry.owner ?? 0),"pid":\#(entry.process.pid),"selected":\#(entry.owner != nil)}"#
                Log.line("SCOPE \(Wire.scopedSourceMarker) \(row)")
            }
        }
        return ScopeResolver.application(processes: processes, roots: roots, helper: config.helperPID,
                                         parent: config.parentPID, excludedBundle: config.excludeBundleID,
                                         process: readScopedProcess)
    }

    /// `--list-source-scope`: which processes an application-scoped capture would include. No tap is created.
    static func listScope(config: Config) -> Int {
        guard case .application(let include) = resolveScope(config: config, report: true) else { return 0 }
        return include.count
    }

    private func describeScope(_ scope: TapScope) {
        switch scope {
        case .global(let exclude):
            Log.info("tap scope: every process except \(exclude.count) of Permagent's own audio process(es)")
        case .application(let include):
            Log.line("SOURCE \(Wire.scopedSourceMarker) application \(config.includeBundleID ?? "") processes=\(include.count)")
        case .unresolved:
            Log.warn("source: no running audio process of \(config.includeBundleID ?? "") could be verified; no system audio is recorded until one can")
        }
    }

    /// Is anything this tap listens to playing right now?
    private func tappedProcessPlaying() -> Bool {
        switch scope {
        case .global(let exclude)?:
            let own = Set(exclude)
            return HAL.audioProcesses().contains { !own.contains($0.object) && HAL.isRunningOutput($0.object) }
        case .application(let include)?:
            return include.contains { HAL.isRunningOutput($0) }
        default:
            return false
        }
    }

    // MARK: build and teardown (on the tap queue)

    private func schedule(reason: String, after delay: Double) {
        guard !stopped else { return }
        pending?.cancel()
        let item = DispatchWorkItem { [weak self] in self?.rebuild(reason: reason) }
        pending = item
        queue.asyncAfter(deadline: .now() + delay, execute: item)
    }

    private func rebuild(reason: String) {
        guard !stopped else { return }
        pending?.cancel()
        pending = nil
        if running { onEvent(.interrupted(reason: reason)) }
        teardown()
        switch build() {
        case .running:
            failures = 0
            reportedUnavailable = nil
            running = true
            monitor.reset()
            builtAtMs = clock.partMs(host: mach_absolute_time())
            onEvent(.running(rate: rate, previousRate: lastRate))
            lastRate = rate
        case .failed(let detail):
            failures += 1
            // said once per cause; the retries that follow are quiet
            if reportedUnavailable != detail {
                reportedUnavailable = detail
                onEvent(.unavailable(detail: detail))
            }
            schedule(reason: "retry", after: RetryLadder.tapDelay(failures: failures))
        }
    }

    private func build() -> Outcome {
        let resolved = SystemTap.resolveScope(config: config, report: false)
        if resolved != scope { describeScope(resolved) }
        scope = resolved
        let description: CATapDescription
        switch resolved {
        case .unresolved:
            return .failed("scope-unresolved")
        case .global(let exclude):
            description = CATapDescription(stereoGlobalTapButExcludeProcesses: exclude)
        case .application(let include):
            description = CATapDescription(stereoMixdownOfProcesses: include)
        }
        description.uuid = UUID()
        description.name = "Permagent meeting capture"
        description.isPrivate = true
        description.muteBehavior = .unmuted

        var tap = HAL.unknown
        var status = AudioHardwareCreateProcessTap(description, &tap)
        guard status == noErr, tap != HAL.unknown else { return .failed("tap-create-\(status)") }
        tapID = tap

        var format = AudioStreamBasicDescription()
        guard HAL.read(tap, kAudioTapPropertyFormat, into: &format) else {
            teardown()
            return .failed("tap-format-unreadable")
        }
        guard format.mFormatID == kAudioFormatLinearPCM,
              format.mFormatFlags & kAudioFormatFlagIsFloat != 0,
              format.mBitsPerChannel == 32,
              (1...8).contains(Int(format.mChannelsPerFrame)),
              format.mSampleRate >= 4_000 else {
            teardown()
            return .failed("tap-format-unsupported")
        }
        guard let output = HAL.defaultDevice(kAudioHardwarePropertyDefaultOutputDevice),
              let uid = HAL.uid(of: output) else {
            teardown()
            return .failed("no-output-device")
        }

        let subTap: [String: Any] = [
            kAudioSubTapUIDKey: description.uuid.uuidString,
            kAudioSubTapDriftCompensationKey: true,
        ]
        let composition: [String: Any] = [
            kAudioAggregateDeviceNameKey: "Permagent meeting capture",
            kAudioAggregateDeviceUIDKey: "ai.permagent.audiocap." + UUID().uuidString,
            kAudioAggregateDeviceMainSubDeviceKey: uid,
            kAudioAggregateDeviceSubDeviceListKey: [[kAudioSubDeviceUIDKey: uid]],
            kAudioAggregateDeviceIsPrivateKey: true,
            kAudioAggregateDeviceIsStackedKey: false,
            kAudioAggregateDeviceTapAutoStartKey: false,
            kAudioAggregateDeviceTapListKey: [subTap],
        ]
        var aggregate = HAL.unknown
        status = AudioHardwareCreateAggregateDevice(composition as CFDictionary, &aggregate)
        guard status == noErr, aggregate != HAL.unknown else {
            teardown()
            return .failed("aggregate-create-\(status)")
        }
        aggregateID = aggregate
        outputUID = uid
        tapFormatRate = format.mSampleRate
        tapChannels = Int(format.mChannelsPerFrame)
        var effective = format.mSampleRate
        if let nominal = HAL.nominalRate(aggregate), nominal != effective {
            Log.info("the tap says \(Int(effective)) Hz, the device runs at \(Int(nominal)) Hz: using the device's rate")
            effective = nominal
        }
        rate = effective

        let channels = tapChannels
        let labelled = effective
        let clock = self.clock
        let monitor = self.monitor
        let deliver = self.onBuffer
        var proc: AudioDeviceIOProcID?
        status = AudioDeviceCreateIOProcIDWithBlock(&proc, aggregate, nil) { _, input, inputTime, _, _ in
            let arrivalMs = clock.partMs(host: mach_absolute_time())
            let list = UnsafeMutableAudioBufferListPointer(UnsafeMutablePointer(mutating: input))
            // the downmix copies: the system reuses this memory as soon as the block returns
            guard let mono = TapBuffers.mono(list, tapChannels: channels) else {
                monitor.reject()
                return
            }
            let stamp: Double? = inputTime.pointee.mFlags.contains(.hostTimeValid)
                ? clock.partMs(host: inputTime.pointee.mHostTime) : nil
            let durationMs = Double(mono.samples.count) / labelled * 1000
            let heardMs = HostStamp.sanitize(stampMs: stamp, arrivalMs: arrivalMs, durationMs: durationMs)
            monitor.note(arrivalMs: arrivalMs, silent: mono.silent)
            deliver(mono.samples, labelled, heardMs)
        }
        guard status == noErr, let proc else {
            teardown()
            return .failed("ioproc-\(status)")
        }
        ioProc = proc

        // a headset going in or out of hands-free mode changes the rate mid-call
        watchDevice(aggregate, kAudioDevicePropertyNominalSampleRate) { [weak self] in
            guard let self, self.running, let nominal = HAL.nominalRate(self.aggregateID), nominal != self.rate else { return }
            Log.info("the device's rate changed to \(Int(nominal)) Hz")
            self.schedule(reason: "device-rate-changed", after: 0.3)
        }
        watchDevice(tap, kAudioTapPropertyFormat) { [weak self] in
            guard let self, self.running else { return }
            var current = AudioStreamBasicDescription()
            guard HAL.read(self.tapID, kAudioTapPropertyFormat, into: &current),
                  current.mSampleRate != self.tapFormatRate || Int(current.mChannelsPerFrame) != self.tapChannels else { return }
            Log.info("the tap's format changed to \(Int(current.mSampleRate)) Hz, \(current.mChannelsPerFrame) channel(s)")
            self.schedule(reason: "tap-format-changed", after: 0.3)
        }
        watchDevice(aggregate, kAudioDevicePropertyDeviceIsAlive) { [weak self] in
            guard let self, self.running, !HAL.isAlive(self.aggregateID) else { return }
            self.schedule(reason: "device-gone", after: 0.3)
        }

        status = AudioDeviceStart(aggregate, proc)
        guard status == noErr else {
            teardown()
            return .failed("device-start-\(status)")
        }
        Log.info("system audio tap running: \(Int(effective)) Hz, \(channels) channel(s), clocked by \(HAL.name(of: output))")
        return .running
    }

    private func teardown() {
        for listener in deviceListeners { listener.remove(from: queue) }
        deviceListeners.removeAll()
        if aggregateID != HAL.unknown {
            if let proc = ioProc {
                _ = AudioDeviceStop(aggregateID, proc)
                _ = AudioDeviceDestroyIOProcID(aggregateID, proc)
            }
            _ = AudioHardwareDestroyAggregateDevice(aggregateID)
        }
        if tapID != HAL.unknown { _ = AudioHardwareDestroyProcessTap(tapID) }
        ioProc = nil
        aggregateID = HAL.unknown
        tapID = HAL.unknown
        running = false
    }

    // MARK: watchers (all called on the tap queue)

    private func watchSystem(_ selector: AudioObjectPropertySelector, _ handler: @escaping () -> Void) {
        if let listener = PropertyListener.add(HAL.system, selector, on: queue, handler) { systemListeners.append(listener) }
    }

    private func watchDevice(_ object: AudioObjectID, _ selector: AudioObjectPropertySelector, _ handler: @escaping () -> Void) {
        if let listener = PropertyListener.add(object, selector, on: queue, handler) { deviceListeners.append(listener) }
    }

    private func currentOutputUID() -> String? {
        HAL.defaultDevice(kAudioHardwarePropertyDefaultOutputDevice).flatMap(HAL.uid(of:))
    }

    private func defaultOutputChanged() {
        guard !stopped else { return }
        // also the moment to try again when the tap could not be built before
        if running, currentOutputUID() == outputUID { return }
        schedule(reason: "default-output-changed", after: 0.3)
    }

    /// The device list changes when our own private device comes and goes, so this only
    /// acts when the running capture is no longer sound. A capture that failed is retried
    /// by its own ladder, not from here.
    private func devicesChanged() {
        guard !stopped, running else { return }
        if HAL.isAlive(aggregateID), currentOutputUID() == outputUID { return }
        schedule(reason: "devices-changed", after: 0.3)
    }

    /// The raw list churns constantly; only a change in what the resolver decides matters.
    private func processesChanged() {
        guard !stopped else { return }
        pendingScope?.cancel()
        let item = DispatchWorkItem { [weak self] in
            guard let self, !self.stopped else { return }
            self.pendingScope = nil
            let resolved = SystemTap.resolveScope(config: self.config, report: false)
            guard resolved != self.scope else { return }
            self.rebuild(reason: "audio-processes-changed")
        }
        pendingScope = item
        queue.asyncAfter(deadline: .now() + 0.5, execute: item)
    }
}
