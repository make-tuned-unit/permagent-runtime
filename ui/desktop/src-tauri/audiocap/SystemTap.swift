// SystemTap.swift — the computer's sound (the other side of the call) through a Core Audio process tap.
//
// macOS 14.4+. A tap on its own never runs, so it sits inside a private aggregate device
// whose main sub-device is the current default output: that device supplies the clock, the
// tap is drift-compensated against it, nothing shows up in Sound settings and no other app
// can see it. Tap auto-start is off: with it on, IO only runs while something is playing,
// and the meeting clock needs a steady stream of (silent) buffers too.
//
// The shape of this setup, and the failure it is built around, come from the yogurt
// recorder (MIT, © 2026 Frigade; see THIRD_PARTY_NOTICES.md): the buffers arrive at the
// aggregate device's rate. With a Bluetooth headset's microphone on, the output runs at
// 16 kHz while the tap's own format can still say 48: the device's nominal rate is used,
// and Track's RateEstimator checks even that against what really arrives.
//
// WHERE THE TAP'S AUDIO IS. The capture device's input streams are read once when it is
// built (TapLayout), and every cycle must have exactly the shape worked out then. What the
// device reports is how many streams there are and how many channels each has; it does not
// say which stream is the tap's. ONE THING IS THEREFORE ASSUMED, as in the reference: the
// tap's buffers come AFTER the output device's own inputs. A cycle with no tap in it is
// always refused (it has too few buffers), but if macOS ever listed the tap first, an output
// device with a two-channel input of its own would have that input recorded as "them".
// Acceptance step B5 (an audio interface with its own stereo input as the output device)
// is what confirms the order.
//
// WHICH PROCESSES. One resolver (`resolveScope`) decides, on every build and every time the
// list of audio processes changes:
//   - normally: everything except Permagent's own processes (ScopeResolver.isOwn);
//   - with `--include-bundle-id`: only that application and the helper processes verified
//     as its own (ancestry AND executable inside the app bundle). If none can be verified
//     there is NO tap: never a global one, never an empty mixdown.
// When only Permagent's own list changes, the running tap's description is updated in place
// (kAudioTapPropertyDescription) and read back; anything else, or a failed update, is a rebuild.
//
// A DEFAULT OUTPUT THAT IS ITSELF AN AGGREGATE (a Multi-Output Device) cannot be a
// sub-device of ours. The clock is then taken from its first real sub-device, else from the
// built-in output; the tap itself listens to processes, not to a device, so what it hears
// does not change. If no real device can be found: `no-system-audio`, detail
// `aggregate-output`, once, and no retries until the default output changes.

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

extension HAL {
    /// The channel count of each stream of a device in one direction, in IO order. nil when it cannot be read.
    static func streamChannels(_ device: AudioObjectID, _ scope: AudioObjectPropertyScope) -> [Int]? {
        var propertyAddress = address(kAudioDevicePropertyStreamConfiguration, scope)
        var size: UInt32 = 0
        guard AudioObjectGetPropertyDataSize(device, &propertyAddress, 0, nil, &size) == noErr else { return nil }
        let bytes = max(Int(size), MemoryLayout<AudioBufferList>.size)
        let storage = UnsafeMutableRawPointer.allocate(byteCount: bytes, alignment: MemoryLayout<AudioBufferList>.alignment)
        defer { storage.deallocate() }
        storage.initializeMemory(as: UInt8.self, repeating: 0, count: bytes)
        guard AudioObjectGetPropertyData(device, &propertyAddress, 0, nil, &size, storage) == noErr else { return nil }
        let list = UnsafeMutableAudioBufferListPointer(storage.bindMemory(to: AudioBufferList.self, capacity: 1))
        return list.map { Int($0.mNumberChannels) }
    }

    /// The device's own input streams: [] when it has none, nil when it has some and they
    /// could not be read. The two are different answers and are never mixed up.
    static func inputShape(_ device: AudioObjectID) -> [Int]? {
        guard isAlive(device) else { return nil }
        var propertyAddress = address(kAudioDevicePropertyStreamConfiguration, kAudioObjectPropertyScopeInput)
        guard AudioObjectHasProperty(device, &propertyAddress) else { return [] }
        return streamChannels(device, kAudioObjectPropertyScopeInput)
    }

    static func isAggregate(_ device: AudioObjectID) -> Bool {
        var transport: UInt32 = 0
        if read(device, kAudioDevicePropertyTransportType, into: &transport), transport == kAudioDeviceTransportTypeAggregate {
            return true
        }
        var classID: AudioClassID = 0
        return read(device, kAudioObjectPropertyClass, into: &classID) && classID == kAudioAggregateDeviceClassID
    }

    static func isBuiltIn(_ device: AudioObjectID) -> Bool {
        var transport: UInt32 = 0
        return read(device, kAudioDevicePropertyTransportType, into: &transport) && transport == kAudioDeviceTransportTypeBuiltIn
    }

    static func hasOutput(_ device: AudioObjectID) -> Bool {
        !(streamChannels(device, kAudioObjectPropertyScopeOutput) ?? []).isEmpty
    }

    static func isRunningSomewhere(_ device: AudioObjectID) -> Bool {
        var running: UInt32 = 0
        return read(device, kAudioDevicePropertyDeviceIsRunningSomewhere, into: &running) && running != 0
    }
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
    /// The tap's channels out of an IOProc input list, one array each (at most two; more are
    /// averaged into one). Same rules as `mono`: nil unless the list has the declared shape.
    static func channels(_ list: UnsafeMutableAudioBufferListPointer, layout: TapLayout) -> (channels: [[Float]], silent: Bool)? {
        guard let parts = tapParts(list, layout: layout) else { return nil }
        return Downmix.channels(parts)
    }

    private static func tapParts(_ list: UnsafeMutableAudioBufferListPointer, layout: TapLayout)
        -> [(samples: UnsafeBufferPointer<Float>, channels: Int)]? {
        guard let range = layout.range(bufferCount: list.count, channelsAt: { Int(list[$0].mNumberChannels) }) else { return nil }
        var parts: [(samples: UnsafeBufferPointer<Float>, channels: Int)] = []
        parts.reserveCapacity(range.count)
        for index in range {
            let buffer = list[index]
            let channels = Int(buffer.mNumberChannels)
            let bytes = Int(buffer.mDataByteSize)
            guard let data = buffer.mData, channels > 0, bytes > 0,
                  bytes % (MemoryLayout<Float>.size * channels) == 0 else { return nil }
            parts.append((samples: UnsafeBufferPointer(start: data.assumingMemoryBound(to: Float.self),
                                                       count: bytes / MemoryLayout<Float>.size), channels: channels))
        }
        return parts
    }

    /// The tap's audio out of an IOProc input list, as one channel. nil unless the list has
    /// exactly the shape the capture device declared when it was built: a stale or partial
    /// cycle is dropped, never read as something it is not.
    static func mono(_ list: UnsafeMutableAudioBufferListPointer, layout: TapLayout) -> (samples: [Float], silent: Bool)? {
        guard let parts = tapParts(list, layout: layout) else { return nil }
        return Downmix.mono(parts)
    }
}

/// The pieces a tap needs around it, shared by the recorder's tap and the permission probe.
@available(macOS 14.4, *)
enum TapPlumbing {
    /// The tap's format, when it is 32-bit float PCM with a sane shape; nil otherwise.
    static func format(of tap: AudioObjectID) -> AudioStreamBasicDescription? {
        var format = AudioStreamBasicDescription()
        guard HAL.read(tap, kAudioTapPropertyFormat, into: &format),
              format.mFormatID == kAudioFormatLinearPCM,
              format.mFormatFlags & kAudioFormatFlagIsFloat != 0,
              format.mBitsPerChannel == 32,
              (1...8).contains(Int(format.mChannelsPerFrame)),
              format.mSampleRate >= 4_000 else { return nil }
        return format
    }

    /// The device that clocks our capture device: the default output itself, or, when that
    /// is an aggregate (a Multi-Output Device), its first real sub-device with output, else
    /// the built-in output. nil when there is no real output device to be found.
    static func clockDevice(for output: AudioObjectID) -> (device: AudioObjectID, uid: String)? {
        if !HAL.isAggregate(output) {
            guard let uid = HAL.uid(of: output) else { return nil }
            return (output, uid)
        }
        let members = HAL.objectIDs(output, kAudioAggregateDevicePropertyActiveSubDeviceList)
        let everything = HAL.objectIDs(HAL.system, kAudioHardwarePropertyDevices)
        let candidates = members + everything.filter { HAL.isBuiltIn($0) }
        for device in candidates where !HAL.isAggregate(device) && HAL.hasOutput(device) {
            if let uid = HAL.uid(of: device) { return (device, uid) }
        }
        return nil
    }

    /// A private aggregate device holding one tap, clocked by `clockUID`.
    static func makeCaptureDevice(name: String, tapUUID: String, clockUID: String) -> (device: AudioObjectID, status: OSStatus) {
        let subTap: [String: Any] = [
            kAudioSubTapUIDKey: tapUUID,
            kAudioSubTapDriftCompensationKey: true,
        ]
        let composition: [String: Any] = [
            kAudioAggregateDeviceNameKey: name,
            kAudioAggregateDeviceUIDKey: "ai.permagent.audiocap." + UUID().uuidString,
            kAudioAggregateDeviceMainSubDeviceKey: clockUID,
            kAudioAggregateDeviceSubDeviceListKey: [[kAudioSubDeviceUIDKey: clockUID]],
            kAudioAggregateDeviceIsPrivateKey: true,
            kAudioAggregateDeviceIsStackedKey: false,
            kAudioAggregateDeviceTapAutoStartKey: false,
            kAudioAggregateDeviceTapListKey: [subTap],
        ]
        var device = HAL.unknown
        let status = AudioHardwareCreateAggregateDevice(composition as CFDictionary, &device)
        return (device, status)
    }

    /// Which input streams of the capture device are the tap's. The device is asked a few
    /// times, 100 ms apart: its tap stream may not be listed in the instant after creation.
    /// UNVERIFIED until a real run: that the capture device lists the tap's stream before IO
    /// starts. If what it lists cannot be explained, the fallback is the one shape that is
    /// safe to accept at IO time: the output device's own input buffers followed by the tap
    /// in the shape its format declares (TapLayout.declared). If the output device's own
    /// inputs cannot be read at all, nothing is assumed and there is no tap (`tap-layout-unknown`).
    static func layout(capture: AudioObjectID, clock: AudioObjectID, format: AudioStreamBasicDescription) -> TapLayout? {
        let tapChannels = Int(format.mChannelsPerFrame)
        guard let clockInput = HAL.inputShape(clock) else {
            Log.warn("the output device's own input streams could not be read: not guessing where the tap is")
            return nil
        }
        var lastSeen: [Int]?
        for attempt in 0..<5 {
            if attempt > 0 { usleep(100_000) }
            lastSeen = HAL.streamChannels(capture, kAudioObjectPropertyScopeInput)
            if let captureInput = lastSeen,
               let layout = TapLayout.plan(captureInput: captureInput, clockDeviceInput: clockInput, tapChannels: tapChannels) {
                return layout
            }
        }
        let seen = lastSeen.map { "\($0)" } ?? "unreadable"
        Log.info("the capture device's input streams (\(seen)) do not show where the tap is; accepting only the output device's inputs \(clockInput) followed by the tap's declared shape")
        return TapLayout.declared(clockDeviceInput: clockInput, tapChannels: tapChannels,
                                  interleaved: format.mFormatFlags & kAudioFormatFlagIsNonInterleaved == 0)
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
        /// Capture stopped for a rebuild (the device is already down): the time until
        /// `running` is silence in the file. `quiet`: nothing but digital silence has ever
        /// arrived, so there is no hole worth reporting.
        case interrupted(reason: String, quiet: Bool)
        case running(rate: Double, previousRate: Double?)
        /// No system audio is being captured, or none has been heard yet. Detail says which.
        case unavailable(detail: String)
        /// The tap was reported as not working and is delivering cycles again (sound or not).
        case runningAgain
        /// The first non-zero sample after the silence hint.
        case cleared
    }

    private enum Outcome {
        case running
        case failed(String, retry: Bool)
    }

    private let config: Config
    private let clock: MeetingClock
    private let queue = DispatchQueue(label: "ai.permagent.audiocap.tap")
    private let monitor = SourceMonitor()
    /// (mono samples, sample rate, part ms heard). Called on the IO thread.
    private let onBuffer: ([[Float]], Double, Double) -> Void
    /// Called on the tap's own queue.
    private let onEvent: (Event) -> Void

    private var tapID = HAL.unknown
    private var aggregateID = HAL.unknown
    private var tapDescription: CATapDescription?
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
    /// The technical failure the shell was last told about; nil once the tap delivers cycles again.
    private var reportedUnavailable: String?
    /// The silence hint has been sent and no non-zero sample has arrived since.
    private var clearPending = false
    /// Watchdog rebuilds in a row that did not produce a single usable cycle.
    private var stalledRebuilds = 0
    private var pending: DispatchWorkItem?
    private var pendingScope: DispatchWorkItem?
    private var builtAtMs: Double = 0
    private var lastWatchdogMs: Double = -.infinity
    /// A non-zero sample has been captured at some point in this run of the helper.
    private var audible = false
    private var silence = SilenceWatch()

    init(config: Config, clock: MeetingClock,
         onBuffer: @escaping ([[Float]], Double, Double) -> Void,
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
                // every 10 s at first; every 30 s once two rebuilds in a row have not helped
                guard nowMs - lastWatchdogMs > (stalledRebuilds >= 2 ? 30_000 : 10_000) else { return }
                lastWatchdogMs = nowMs
                // the tap "runs" but two rebuilt taps delivered no usable cycle: the shell is told
                if stalledRebuilds >= 2 { report(unavailable: "no-usable-cycles") }
                stalledRebuilds += 1
                Log.warn("system audio delivered no usable cycle for \(Int(quietMs)) ms (\(seen.rejected) cycles refused): building the tap again (\(stalledRebuilds) in a row)")
                schedule(reason: "stalled", after: 0)
                return
            }
            if seen.buffers > 0 {
                stalledRebuilds = 0
                if reportedUnavailable != nil {
                    // a technical failure is over as soon as cycles arrive, whether or not anyone is speaking
                    reportedUnavailable = nil
                    onEvent(.runningAgain)
                }
            }
            if seen.everHeard {
                if !audible {
                    audible = true
                    Log.info("system audio is arriving (non-zero samples captured)")
                }
                if clearPending {
                    clearPending = false
                    onEvent(.cleared)
                }
                return
            }
            // heard earlier in this run: the permission is proven and a quiet stretch is only quiet
            guard !audible else { return }
            switch silence.check(nowMs: nowMs, silentSinceMs: seen.silentSinceMs, tappedProcessPlaying: tappedProcessPlaying()) {
            case .none:
                break
            case .rebuild:
                // a tap made before the permission was given may stay silent after it is
                Log.info("system audio: only digital silence while another app plays; building the tap again")
                rebuild(reason: "silent-recheck", quiet: true)
            case .warn:
                raiseSilenceHint()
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

    // MARK: the silence hint

    /// Two rebuilt taps have delivered only zeros while something was playing. That is what
    /// a refused permission looks like, and also what a silent call looks like, so the hint
    /// is `silent-so-far` and the shell must show it as a hint that clears itself. The probe
    /// (Probe.swift) is NOT run here: what it proves is unverified, and starting an output
    /// engine and a second tap in the middle of a call is not worth an answer that cannot be
    /// trusted yet. It stays available as `--probe-system-audio` for the acceptance experiment.
    private func raiseSilenceHint() {
        Log.warn("system audio has been digital silence since the recording began while another app is playing: System Audio Recording may not be allowed for Permagent, or that app is playing silence")
        clearPending = true
        onEvent(.unavailable(detail: "silent-so-far"))
    }

    // MARK: scope

    static func resolveScope(config: Config, report: Bool) -> TapScope {
        var processes = HAL.audioProcesses()
        // this helper is named explicitly, so the resolved set does not change the moment Core Audio lists it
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

    /// Permagent's own list changed and nothing else: tell the running tap, and read the
    /// answer back. false means "not applied": the caller rebuilds instead.
    private func updateExclusions(_ exclude: [AudioObjectID]) -> Bool {
        guard running, tapID != HAL.unknown, let description = tapDescription else { return false }
        description.processes = exclude
        var propertyAddress = HAL.address(kAudioTapPropertyDescription)
        var object: CATapDescription = description
        let size = UInt32(MemoryLayout<CATapDescription>.size)
        guard AudioObjectSetPropertyData(tapID, &propertyAddress, 0, nil, size, &object) == noErr else { return false }
        var current: Unmanaged<CATapDescription>?
        var currentSize = UInt32(MemoryLayout<Unmanaged<CATapDescription>?>.size)
        guard AudioObjectGetPropertyData(tapID, &propertyAddress, 0, nil, &currentSize, &current) == noErr,
              let current else { return false }
        // taken unretained: if the system handed over a reference, one small object leaks per
        // change, which is better than releasing one that was not ours
        return current.takeUnretainedValue().processes.sorted() == exclude.sorted()
    }

    // MARK: build and teardown (on the tap queue)

    private func schedule(reason: String, after delay: Double) {
        guard !stopped else { return }
        pending?.cancel()
        let item = DispatchWorkItem { [weak self] in self?.rebuild(reason: reason) }
        pending = item
        queue.asyncAfter(deadline: .now() + delay, execute: item)
    }

    private func report(unavailable detail: String) {
        // said once per cause; the retries that follow are quiet
        guard reportedUnavailable != detail else { return }
        reportedUnavailable = detail
        onEvent(.unavailable(detail: detail))
    }

    private func rebuild(reason: String, quiet: Bool = false) {
        guard !stopped else { return }
        pending?.cancel()
        pending = nil
        // the device goes down first, so no late cycle can start a run after the track was told
        let wasRunning = running
        teardown()
        if wasRunning { onEvent(.interrupted(reason: reason, quiet: quiet)) }
        switch build() {
        case .running:
            failures = 0
            running = true
            monitor.reset()
            builtAtMs = clock.partMs(host: mach_absolute_time())
            onEvent(.running(rate: rate, previousRate: lastRate))
            lastRate = rate
        case .failed(let detail, let retry):
            failures += 1
            report(unavailable: detail)
            if retry { schedule(reason: "retry", after: RetryLadder.tapDelay(failures: failures)) }
        }
    }

    private func build() -> Outcome {
        let resolved = SystemTap.resolveScope(config: config, report: false)
        if resolved != scope { describeScope(resolved) }
        scope = resolved
        let description: CATapDescription
        switch resolved {
        case .unresolved:
            return .failed("scope-unresolved", retry: true)
        case .global(let exclude):
            description = CATapDescription(stereoGlobalTapButExcludeProcesses: exclude)
        case .application(let include):
            description = CATapDescription(stereoMixdownOfProcesses: include)
        }
        description.uuid = UUID()
        description.name = "Permagent meeting capture"
        description.isPrivate = true
        description.muteBehavior = .unmuted

        guard let output = HAL.defaultDevice(kAudioHardwarePropertyDefaultOutputDevice),
              let uid = HAL.uid(of: output) else {
            return .failed("no-output-device", retry: true)
        }
        outputUID = uid
        guard let clockSource = TapPlumbing.clockDevice(for: output) else {
            Log.warn("the default output (\(HAL.name(of: output))) is an aggregate device with no real output device in it to take a clock from")
            return .failed("aggregate-output", retry: false)
        }
        if clockSource.device != output {
            Log.info("the default output (\(HAL.name(of: output))) is an aggregate device: clocked by \(HAL.name(of: clockSource.device)) instead")
        }

        var tap = HAL.unknown
        var status = AudioHardwareCreateProcessTap(description, &tap)
        guard status == noErr, tap != HAL.unknown else { return .failed("tap-create-\(status)", retry: true) }
        tapID = tap
        tapDescription = description

        guard let format = TapPlumbing.format(of: tap) else {
            teardown()
            return .failed("tap-format-unsupported", retry: true)
        }
        let made = TapPlumbing.makeCaptureDevice(name: "Permagent meeting capture",
                                                 tapUUID: description.uuid.uuidString, clockUID: clockSource.uid)
        guard made.status == noErr, made.device != HAL.unknown else {
            teardown()
            return .failed("aggregate-create-\(made.status)", retry: true)
        }
        let aggregate = made.device
        aggregateID = aggregate
        tapFormatRate = format.mSampleRate
        tapChannels = Int(format.mChannelsPerFrame)
        guard let layout = TapPlumbing.layout(capture: aggregate, clock: clockSource.device, format: format) else {
            teardown()
            // nothing a timer could change: tried again when the output device changes
            return .failed("tap-layout-unknown", retry: false)
        }
        var effective = format.mSampleRate
        if let nominal = HAL.nominalRate(aggregate), nominal != effective {
            Log.info("the tap says \(Int(effective)) Hz, the device runs at \(Int(nominal)) Hz: using the device's rate")
            effective = nominal
        }
        rate = effective

        let labelled = effective
        let clock = self.clock
        let monitor = self.monitor
        let deliver = self.onBuffer
        var proc: AudioDeviceIOProcID?
        status = AudioDeviceCreateIOProcIDWithBlock(&proc, aggregate, nil) { _, input, inputTime, _, _ in
            let arrivalMs = clock.partMs(host: mach_absolute_time())
            let list = UnsafeMutableAudioBufferListPointer(UnsafeMutablePointer(mutating: input))
            // the copy is made here: the system reuses this memory as soon as the block returns.
            // The channels are kept as they are (the archive is stereo when the tap is); the
            // live stream's mono is their average, made by the track.
            guard let heard = TapBuffers.channels(list, layout: layout) else {
                monitor.reject()
                return
            }
            let stamp: Double? = inputTime.pointee.mFlags.contains(.hostTimeValid)
                ? clock.partMs(host: inputTime.pointee.mHostTime) : nil
            let durationMs = Double(heard.channels[0].count) / labelled * 1000
            let heardMs = HostStamp.sanitize(stampMs: stamp, arrivalMs: arrivalMs, durationMs: durationMs)
            monitor.note(arrivalMs: arrivalMs, silent: heard.silent)
            deliver(heard.channels, labelled, heardMs)
        }
        guard status == noErr, let proc else {
            teardown()
            return .failed("ioproc-\(status)", retry: true)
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
            return .failed("device-start-\(status)", retry: true)
        }
        Log.info("system audio tap running: \(Int(effective)) Hz, \(tapChannels) channel(s), input streams \(layout.channelsPerBuffer) with the tap at \(layout.tap.lowerBound)..<\(layout.tap.upperBound), clocked by \(HAL.name(of: clockSource.device))")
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
        tapDescription = nil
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
            // one of Permagent's own audio processes came or went: no need to stop listening
            if case .global(let exclude) = resolved, case .global(_)? = self.scope, self.updateExclusions(exclude) {
                self.scope = resolved
                Log.info("tap scope updated in place: every process except \(exclude.count) of Permagent's own audio process(es)")
                return
            }
            self.rebuild(reason: "audio-processes-changed")
        }
        pendingScope = item
        queue.asyncAfter(deadline: .now() + 0.5, execute: item)
    }
}
