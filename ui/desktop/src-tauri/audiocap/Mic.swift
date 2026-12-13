// Mic.swift — the microphone, and the Core Audio property helpers both sources share.
//
// AVAudioEngine's input node with a tap, first channel only, float32 end to end (no integer
// truncation before the archive). Voice processing stays OFF (MicPolicy, checked at every start):
// with it on, the call app sharing the microphone gets near silence for as long as we run.
// The call coming back out of the speakers is dealt with after the fact (echo node E1).
//
// Techniques taken from the yogurt recorder (MIT, © 2026 Frigade; see
// THIRD_PARTY_NOTICES.md) and the failures behind them:
//   - the tap is installed with `format: nil` after checking the bus has a real format. A
//     tap that asks for a remembered format throws an Objective-C exception after a device
//     switch, and Swift cannot catch it;
//   - the input unit does not convert rates, so its client format is set to the hardware
//     rate before the tap goes in. Without that, a 44.1 or 96 kHz interface refuses to
//     start (-10868);
//   - on AVAudioEngineConfigurationChange the SAME engine is started again, which takes
//     milliseconds; a new engine is built only when that fails;
//   - a microphone that will not start (a call app still setting it up) is retried after
//     1, 2, 4 s and then every 5 s for the whole meeting.

import AVFoundation
import CoreAudio
import Foundation

// MARK: Core Audio properties

enum HAL {
    static let system = AudioObjectID(kAudioObjectSystemObject)
    static let unknown = AudioObjectID(kAudioObjectUnknown)

    static func address(_ selector: AudioObjectPropertySelector,
                        _ scope: AudioObjectPropertyScope = kAudioObjectPropertyScopeGlobal) -> AudioObjectPropertyAddress {
        AudioObjectPropertyAddress(mSelector: selector, mScope: scope, mElement: kAudioObjectPropertyElementMain)
    }

    /// Reads a fixed-size property into `value`. false when the object or the property is not there.
    static func read<T>(_ object: AudioObjectID, _ selector: AudioObjectPropertySelector,
                        _ scope: AudioObjectPropertyScope = kAudioObjectPropertyScopeGlobal,
                        into value: inout T) -> Bool {
        var propertyAddress = address(selector, scope)
        var size = UInt32(MemoryLayout<T>.size)
        return AudioObjectGetPropertyData(object, &propertyAddress, 0, nil, &size, &value) == noErr
    }

    static func objectIDs(_ object: AudioObjectID, _ selector: AudioObjectPropertySelector,
                          _ scope: AudioObjectPropertyScope = kAudioObjectPropertyScopeGlobal) -> [AudioObjectID] {
        var propertyAddress = address(selector, scope)
        var size: UInt32 = 0
        guard AudioObjectGetPropertyDataSize(object, &propertyAddress, 0, nil, &size) == noErr, size > 0 else { return [] }
        var ids = [AudioObjectID](repeating: 0, count: Int(size) / MemoryLayout<AudioObjectID>.size)
        guard AudioObjectGetPropertyData(object, &propertyAddress, 0, nil, &size, &ids) == noErr else { return [] }
        return Array(ids.prefix(Int(size) / MemoryLayout<AudioObjectID>.size))
    }

    static func string(_ object: AudioObjectID, _ selector: AudioObjectPropertySelector) -> String? {
        var propertyAddress = address(selector)
        var size = UInt32(MemoryLayout<Unmanaged<CFString>?>.size)
        var value: Unmanaged<CFString>?
        guard AudioObjectGetPropertyData(object, &propertyAddress, 0, nil, &size, &value) == noErr,
              let value else { return nil }
        return value.takeRetainedValue() as String
    }

    static func defaultDevice(_ selector: AudioObjectPropertySelector) -> AudioObjectID? {
        var device = unknown
        guard read(system, selector, into: &device), device != unknown else { return nil }
        return device
    }

    static func uid(of device: AudioObjectID) -> String? {
        string(device, kAudioDevicePropertyDeviceUID)
    }

    static func name(of object: AudioObjectID?) -> String {
        guard let object, let name = string(object, kAudioObjectPropertyName) else { return "unknown" }
        return name
    }

    static func device(forUID uid: String) -> AudioObjectID? {
        var propertyAddress = address(kAudioHardwarePropertyTranslateUIDToDevice)
        var qualifier = uid as CFString
        var device = unknown
        var size = UInt32(MemoryLayout<AudioObjectID>.size)
        let status = withUnsafePointer(to: &qualifier) { pointer in
            AudioObjectGetPropertyData(system, &propertyAddress, UInt32(MemoryLayout<CFString>.size), pointer, &size, &device)
        }
        guard status == noErr, device != unknown else { return nil }
        return device
    }

    /// The device with this UID, if it is connected now and has input streams.
    static func inputDevice(forUID uid: String) -> AudioObjectID? {
        guard let device = device(forUID: uid) else { return nil }
        var propertyAddress = address(kAudioDevicePropertyStreams, kAudioObjectPropertyScopeInput)
        var size: UInt32 = 0
        guard AudioObjectGetPropertyDataSize(device, &propertyAddress, 0, nil, &size) == noErr, size > 0 else { return nil }
        return device
    }

    static func nominalRate(_ device: AudioObjectID) -> Double? {
        var rate = Float64(0)
        guard read(device, kAudioDevicePropertyNominalSampleRate, into: &rate), rate > 0 else { return nil }
        return rate
    }

    static func isAlive(_ device: AudioObjectID) -> Bool {
        var alive: UInt32 = 0
        return read(device, kAudioDevicePropertyDeviceIsAlive, into: &alive) && alive != 0
    }
}

/// A property listener that can be removed again: the block is kept as the block it was registered as.
struct PropertyListener {
    let object: AudioObjectID
    let address: AudioObjectPropertyAddress
    let block: AudioObjectPropertyListenerBlock

    static func add(_ object: AudioObjectID, _ selector: AudioObjectPropertySelector,
                    on queue: DispatchQueue, _ handler: @escaping () -> Void) -> PropertyListener? {
        var propertyAddress = HAL.address(selector)
        let block: AudioObjectPropertyListenerBlock = { _, _ in handler() }
        guard AudioObjectAddPropertyListenerBlock(object, &propertyAddress, queue, block) == noErr else { return nil }
        return PropertyListener(object: object, address: propertyAddress, block: block)
    }

    func remove(from queue: DispatchQueue) {
        var propertyAddress = address
        _ = AudioObjectRemovePropertyListenerBlock(object, &propertyAddress, queue, block)
    }
}

// MARK: what a source has delivered lately

/// Written from the audio thread, read from the health timer.
final class SourceMonitor {
    struct Snapshot {
        var lastArrivalMs: Double = -.infinity
        var buffers = 0
        var rejected = 0
        /// A non-zero sample has arrived since the last reset.
        var everHeard = false
        /// Part time since which every sample has been exactly zero; nil when the last buffer was not.
        var silentSinceMs: Double?
    }

    private let lock = NSLock()
    private var state = Snapshot()

    func note(arrivalMs: Double, silent: Bool) {
        lock.lock()
        state.lastArrivalMs = arrivalMs
        state.buffers += 1
        if silent {
            if state.silentSinceMs == nil { state.silentSinceMs = arrivalMs }
        } else {
            state.everHeard = true
            state.silentSinceMs = nil
        }
        lock.unlock()
    }

    func reject() {
        lock.lock()
        state.rejected += 1
        lock.unlock()
    }

    func reset() {
        lock.lock()
        state = Snapshot()
        lock.unlock()
    }

    func snapshot() -> Snapshot {
        lock.lock()
        defer { lock.unlock() }
        return state
    }
}

// MARK: the microphone

/// Which input of a multi-input interface is the microphone. The archive keeps one channel:
/// input 1, unless it is silent and input 2 is not (a USB interface with the microphone on
/// input 2 must not archive silence). Decided from the first seconds of audio.
struct MicChannelPicker {
    /// Peak under this (-80 dBFS) is silence on that input.
    static let silentPeak: Float = 1e-4
    /// Input 1 above this (-60 dBFS) is the microphone at once; no need to wait.
    static let loudPeak: Float = 1e-3
    static let patienceMs: Double = 2_000

    private(set) var peaks: [Float] = [0, 0]

    mutating func observe(first: Float, second: Float) {
        peaks[0] = max(peaks[0], first)
        peaks[1] = max(peaks[1], second)
    }

    /// 0 or 1 once known; nil while it is worth waiting. `elapsedMs` is how much audio has been seen.
    func decision(elapsedMs: Double) -> Int? {
        if peaks[0] >= MicChannelPicker.loudPeak { return 0 }
        guard elapsedMs >= MicChannelPicker.patienceMs else { return nil }
        return peaks[0] < MicChannelPicker.silentPeak && peaks[1] >= MicChannelPicker.silentPeak ? 1 : 0
    }
}

/// Holds a many-input interface's first buffers until the picker has decided, then passes them on.
/// Interfaces with one input never wait. Used on the engine's tap thread only.
final class MicChannelChooser {
    typealias Delivery = (samples: [Float], rate: Double, heardMs: Double)
    private var picker = MicChannelPicker()
    private(set) var chosen: Int?
    private var held: [(first: [Float], second: [Float], rate: Double, heardMs: Double)] = []
    private var startMs: Double?

    /// What to deliver now for a buffer of two inputs' samples.
    func feed(first: [Float], second: [Float], rate: Double, heardMs: Double) -> [Delivery] {
        if let chosen { return [(chosen == 0 ? first : second, rate, heardMs)] }
        if startMs == nil { startMs = heardMs }
        held.append((first, second, rate, heardMs))
        picker.observe(first: first.reduce(0) { max($0, abs($1)) }, second: second.reduce(0) { max($0, abs($1)) })
        let elapsed = heardMs + Double(first.count) / rate * 1000 - (startMs ?? heardMs)
        guard let decided = picker.decision(elapsedMs: elapsed) else { return [] }
        chosen = decided
        Log.info("microphone: archiving input \(decided + 1) (peaks input 1 \(picker.peaks[0]), input 2 \(picker.peaks[1]))")
        let out = held.map { Delivery(decided == 0 ? $0.first : $0.second, $0.rate, $0.heardMs) }
        held = []
        return out
    }
}

/// Keeps one `MicChannelChooser` per microphone device: a reinstalled tap on the same device (a
/// configuration change, a rebuild) keeps the decision, so the archive never switches input
/// inside one file; a different device decides afresh.
struct MicChannelKeeper {
    private var key: String?
    private var current = MicChannelChooser()

    mutating func chooser(forDevice device: String) -> MicChannelChooser {
        if key != device {
            key = device
            current = MicChannelChooser()
        }
        return current
    }
}

enum MicBuffers {
    /// The first channel of a tap buffer as float32 (a many-channel interface's first input).
    static func firstChannel(_ buffer: AVAudioPCMBuffer) -> [Float]? { channel(buffer, 0) }

    /// One channel (0-based) of a tap buffer as float32.
    /// Read from the buffer list itself, which has one layout rule for every format: an
    /// interleaved buffer holds all channels frame by frame, otherwise there is one buffer
    /// per channel.
    static func channel(_ buffer: AVAudioPCMBuffer, _ index: Int) -> [Float]? {
        let frames = Int(buffer.frameLength)
        let format = buffer.format
        guard frames > 0, index >= 0, Int(format.channelCount) > index else { return nil }
        let list = UnsafeMutableAudioBufferListPointer(UnsafeMutablePointer(mutating: buffer.audioBufferList))
        let listIndex = format.isInterleaved ? 0 : index
        guard listIndex < list.count, let data = list[listIndex].mData else { return nil }
        let first = list[listIndex]
        let offset = format.isInterleaved ? index : 0
        let stride = format.isInterleaved ? Int(format.channelCount) : 1
        let available = Int(first.mDataByteSize)
        var out = [Float](repeating: 0, count: frames)
        switch format.commonFormat {
        case .pcmFormatFloat32:
            guard available >= frames * stride * MemoryLayout<Float>.size else { return nil }
            let source = data.assumingMemoryBound(to: Float.self)
            for index in 0..<frames {
                let value = source[index * stride + offset]
                out[index] = value.isFinite ? value : 0
            }
        case .pcmFormatInt16:
            guard available >= frames * stride * MemoryLayout<Int16>.size else { return nil }
            let source = data.assumingMemoryBound(to: Int16.self)
            for index in 0..<frames { out[index] = Float(source[index * stride + offset]) / 32_768 }
        case .pcmFormatInt32:
            guard available >= frames * stride * MemoryLayout<Int32>.size else { return nil }
            let source = data.assumingMemoryBound(to: Int32.self)
            for index in 0..<frames { out[index] = Float(source[index * stride + offset]) / 2_147_483_648 }
        default:
            return nil
        }
        return out
    }
}

final class Mic {
    enum Event {
        /// The microphone stopped and is being brought back: the time until `running` is silence.
        case interrupted(reason: String)
        case running(rate: Double, device: String, previousRate: Double?)
        /// It could not be started; retries are under way.
        case unavailable(detail: String)
        /// The chosen microphone is not there (any more): recording from Auto.
        case gone
    }

    private let clock: MeetingClock
    private let queue = DispatchQueue(label: "ai.permagent.audiocap.mic")
    private let monitor = SourceMonitor()
    /// (mono samples, sample rate, part ms heard). Called on the engine's tap thread.
    private let onBuffer: ([Float], Double, Double) -> Void
    /// Called on the microphone's own queue.
    private let onEvent: (Event) -> Void

    private var engine: AVAudioEngine?
    /// nil is Auto.
    private var selectedUID: String?
    /// The input-choice decision, kept across tap reinstalls on the same device.
    private var channelKeeper = MicChannelKeeper()
    private var started = false
    private var stopped = false
    private var failures = 0
    private var unavailableReported = false
    private var lastRate: Double?
    private var pending: DispatchWorkItem?
    private var listeners: [PropertyListener] = []
    private var observer: NSObjectProtocol?
    private var startedAtMs: Double = 0
    private var lastWatchdogMs: Double = -.infinity

    init(clock: MeetingClock, uid: String?,
         onBuffer: @escaping ([Float], Double, Double) -> Void,
         onEvent: @escaping (Event) -> Void) {
        self.clock = clock
        self.selectedUID = uid
        self.onBuffer = onBuffer
        self.onEvent = onEvent
    }

    // MARK: called by the recorder

    /// Call only once microphone access has been granted.
    func start() {
        queue.async { [self] in
            guard !started, !stopped else { return }
            started = true
            // Auto follows the Mac's input; a chosen microphone stays put until it is unplugged
            if let listener = PropertyListener.add(HAL.system, kAudioHardwarePropertyDefaultInputDevice, on: queue, { [weak self] in
                guard let self, self.selectedUID == nil else { return }
                self.schedule(reason: "default-input-changed", after: 0.3)
            }) { listeners.append(listener) }
            if let listener = PropertyListener.add(HAL.system, kAudioHardwarePropertyDevices, on: queue, { [weak self] in
                guard let self, let uid = self.selectedUID, HAL.inputDevice(forUID: uid) == nil else { return }
                self.schedule(reason: "selected-microphone-unplugged", after: 0.3)
            }) { listeners.append(listener) }
            observer = NotificationCenter.default.addObserver(
                forName: .AVAudioEngineConfigurationChange, object: nil, queue: nil
            ) { [weak self] note in
                guard let self else { return }
                let changed = note.object as AnyObject?
                self.queue.async {
                    if let engine = self.engine, changed === engine { self.configurationChanged() }
                }
            }
            bringUp()
        }
    }

    /// `mic <uid|auto>` from the shell: switch without stopping the recording.
    func select(uid: String?) {
        queue.async { [self] in
            guard !stopped else { return }
            guard started else {
                // access has not been granted yet: remembered for when it is
                selectedUID = uid
                return
            }
            if let uid, HAL.inputDevice(forUID: uid) == nil {
                Log.warn("the requested microphone is not connected: recording from the default input")
                onEvent(.gone)
                if selectedUID == nil, engine != nil { return }
                selectedUID = nil
            } else {
                if uid == selectedUID, engine != nil { return }
                selectedUID = uid
            }
            pending?.cancel()
            pending = nil
            if let engine {
                // stopped first, so no late buffer can start a run after the track was told
                halt(engine)
                onEvent(.interrupted(reason: "microphone-switch"))
                // the same engine on another device loses far less than a new engine
                let target = selectedUID.flatMap(HAL.inputDevice(forUID:))
                    ?? HAL.defaultDevice(kAudioHardwarePropertyDefaultInputDevice)
                if let target, move(engine, to: target) {
                    cameUp(engine)
                    return
                }
                Log.warn("moving the microphone failed: building it again")
            }
            tearDown()
            bringUp()
        }
    }

    /// Once a second, from the recorder's health timer.
    func tick(nowMs: Double) {
        queue.async { [self] in
            guard !stopped, pending == nil, let engine else { return }
            let seen = monitor.snapshot()
            let quietMs = nowMs - max(seen.lastArrivalMs, startedAtMs)
            guard !engine.isRunning || quietMs > 3_000 else { return }
            guard nowMs - lastWatchdogMs > 10_000 else { return }
            lastWatchdogMs = nowMs
            Log.warn("microphone delivered nothing for \(Int(quietMs)) ms: building it again")
            rebuild(reason: "stalled")
        }
    }

    func stop(timeout: Double) {
        let done = DispatchSemaphore(value: 0)
        queue.async { [self] in
            stopped = true
            pending?.cancel()
            pending = nil
            for listener in listeners { listener.remove(from: queue) }
            listeners.removeAll()
            if let observer { NotificationCenter.default.removeObserver(observer) }
            observer = nil
            tearDown()
            done.signal()
        }
        if done.wait(timeout: .now() + timeout) == .timedOut {
            Log.warn("the microphone is still shutting down; leaving it to process exit")
        }
    }

    // MARK: on the microphone queue

    private func schedule(reason: String, after delay: Double) {
        guard !stopped else { return }
        pending?.cancel()
        let item = DispatchWorkItem { [weak self] in
            guard let self else { return }
            self.pending = nil
            self.rebuild(reason: reason)
        }
        pending = item
        queue.asyncAfter(deadline: .now() + delay, execute: item)
    }

    private func rebuild(reason: String) {
        guard !stopped else { return }
        // the engine goes down first, so no late buffer can start a run after the track was told
        let wasUp = engine != nil
        tearDown()
        if wasUp { onEvent(.interrupted(reason: reason)) }
        bringUp()
    }

    private func halt(_ engine: AVAudioEngine) {
        engine.inputNode.removeTap(onBus: 0)
        engine.stop()
    }

    private func tearDown() {
        guard let engine else { return }
        halt(engine)
        self.engine = nil
    }

    /// A new engine on the chosen microphone, or on the default input.
    private func bringUp() {
        guard !stopped else { return }
        if let uid = selectedUID, HAL.inputDevice(forUID: uid) == nil {
            Log.warn("the chosen microphone is not connected: recording from the default input")
            selectedUID = nil
            onEvent(.gone)
        }
        let wanted = selectedUID.flatMap(HAL.inputDevice(forUID:))
        guard wanted != nil || HAL.defaultDevice(kAudioHardwarePropertyDefaultInputDevice) != nil else {
            failed(detail: "no-input-device")
            return
        }
        let engine = AVAudioEngine()
        let input = engine.inputNode
        // Voice processing must be off (AGC, echo cancellation and noise suppression would also
        // silence the call app on this microphone). It is off by default; this reads the state
        // and only changes it if it is not.
        if MicPolicy.needsChange(current: input.isVoiceProcessingEnabled) {
            do {
                try input.setVoiceProcessingEnabled(MicPolicy.voiceProcessing)
            } catch {
                Log.warn("voice processing could not be turned off on the microphone: \(describe(error))")
            }
        }
        Log.info("microphone voice processing: \(input.isVoiceProcessingEnabled ? "ON (unexpected)" : "off")")
        if let wanted, !point(input, at: wanted) {
            failed(detail: "device-refused")
            return
        }
        guard installTap(on: engine) else {
            failed(detail: "no-input-format")
            return
        }
        engine.prepare()
        do {
            try engine.start()
        } catch {
            Log.warn("the microphone did not start: \(describe(error))")
            input.removeTap(onBus: 0)
            failed(detail: "start-failed")
            return
        }
        self.engine = engine
        cameUp(engine)
    }

    private func cameUp(_ engine: AVAudioEngine) {
        failures = 0
        unavailableReported = false
        monitor.reset()
        startedAtMs = clock.partMs(host: mach_absolute_time())
        let rate = engine.inputNode.inputFormat(forBus: 0).sampleRate
        let device = selectedUID.flatMap(HAL.inputDevice(forUID:))
            ?? HAL.defaultDevice(kAudioHardwarePropertyDefaultInputDevice)
        onEvent(.running(rate: rate, device: HAL.name(of: device), previousRate: lastRate))
        lastRate = rate
    }

    private func failed(detail: String) {
        failures += 1
        if !unavailableReported {
            unavailableReported = true
            onEvent(.unavailable(detail: detail))
        }
        // a chosen microphone that keeps failing gives way to the default input
        if failures >= 2, selectedUID != nil {
            Log.warn("the chosen microphone will not start: recording from the default input")
            selectedUID = nil
            onEvent(.gone)
        }
        let delay = RetryLadder.micDelay(failures: failures)
        // the log keeps the first tries and then one a minute: a microphone that never comes back must not fill it
        if failures <= 3 || failures % 12 == 0 {
            Log.warn("microphone unavailable (\(detail)); try \(failures + 1) in \(Int(delay)) s")
        }
        schedule(reason: "retry", after: delay)
    }

    /// The engine stopped itself because a device or a format moved under it.
    private func configurationChanged() {
        guard !stopped, let engine else { return }
        // still running: nothing was interrupted (our own device switch also posts this notice)
        if engine.isRunning, selectedUID.map({ HAL.inputDevice(forUID: $0) != nil }) ?? true {
            Log.info("microphone configuration changed; the engine is still running")
            return
        }
        halt(engine)
        onEvent(.interrupted(reason: "configuration-changed"))
        // the chosen microphone was unplugged: never start the old engine on it again
        if let uid = selectedUID, HAL.inputDevice(forUID: uid) == nil {
            tearDown()
            bringUp()
            return
        }
        if installTap(on: engine) {
            engine.prepare()
            do {
                try engine.start()
                cameUp(engine)
                return
            } catch {
                Log.warn("restarting the microphone failed (\(describe(error))): building it again")
                engine.inputNode.removeTap(onBus: 0)
            }
        }
        tearDown()
        bringUp()
    }

    /// `engine` has been halted.
    private func move(_ engine: AVAudioEngine, to device: AudioObjectID) -> Bool {
        guard point(engine.inputNode, at: device), installTap(on: engine) else { return false }
        engine.prepare()
        do {
            try engine.start()
        } catch {
            engine.inputNode.removeTap(onBus: 0)
            return false
        }
        return true
    }

    /// Records from this device instead of the default. CurrentDevice is a global property of the input unit.
    private func point(_ input: AVAudioInputNode, at device: AudioObjectID) -> Bool {
        guard let unit = input.audioUnit else { return false }
        var target = device
        let status = AudioUnitSetProperty(unit, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global, 0,
                                          &target, UInt32(MemoryLayout<AudioObjectID>.size))
        if status != noErr { Log.warn("the microphone could not be selected: status \(status)") }
        return status == noErr
    }

    /// The input unit's client side follows the hardware's sample rate (44.1, 48, 96 kHz, or a headset's 16).
    private func matchClientRate(_ unit: AudioUnit) {
        var hardware = AudioStreamBasicDescription()
        var client = AudioStreamBasicDescription()
        var size = UInt32(MemoryLayout<AudioStreamBasicDescription>.size)
        guard AudioUnitGetProperty(unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Input, 1, &hardware, &size) == noErr,
              hardware.mSampleRate > 0 else { return }
        size = UInt32(MemoryLayout<AudioStreamBasicDescription>.size)
        guard AudioUnitGetProperty(unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Output, 1, &client, &size) == noErr,
              client.mSampleRate != hardware.mSampleRate else { return }
        Log.info("the microphone runs at \(Int(hardware.mSampleRate)) Hz, not \(Int(client.mSampleRate)) Hz: following it")
        client.mSampleRate = hardware.mSampleRate
        let status = AudioUnitSetProperty(unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Output, 1, &client, size)
        if status != noErr { Log.warn("the microphone's rate could not be set: status \(status)") }
    }

    /// The tap, in whatever format the bus has now. false when the bus has no usable format (no microphone).
    private func installTap(on engine: AVAudioEngine) -> Bool {
        let input = engine.inputNode
        if let unit = input.audioUnit { matchClientRate(unit) }
        let format = input.inputFormat(forBus: 0)
        guard format.sampleRate > 0, format.channelCount > 0 else { return false }
        let clock = self.clock
        let monitor = self.monitor
        let deliver = self.onBuffer
        let device = selectedUID.flatMap(HAL.inputDevice(forUID:)) ?? HAL.defaultDevice(kAudioHardwarePropertyDefaultInputDevice)
        let chooser = channelKeeper.chooser(forDevice: device.flatMap(HAL.uid(of:)) ?? "unknown")
        Log.info("microphone input: \(format.channelCount) channel(s) at \(Int(format.sampleRate)) Hz")
        input.installTap(onBus: 0, bufferSize: AVAudioFrameCount(format.sampleRate / 10), format: nil) { buffer, when in
            let arrivalMs = clock.partMs(host: mach_absolute_time())
            let rate = buffer.format.sampleRate
            guard rate > 0, let samples = MicBuffers.firstChannel(buffer) else {
                monitor.reject()
                return
            }
            let stamp: Double? = when.isHostTimeValid ? clock.partMs(host: when.hostTime) : nil
            let durationMs = Double(samples.count) / rate * 1000
            let heardMs = HostStamp.sanitize(stampMs: stamp, arrivalMs: arrivalMs, durationMs: durationMs)
            monitor.note(arrivalMs: arrivalMs, silent: false)
            // an interface with several inputs: the microphone is input 1 unless that one is silent
            // and input 2 is not (decided from the first seconds; the buffers wait until then)
            if buffer.format.channelCount > 1, let second = MicBuffers.channel(buffer, 1) {
                for part in chooser.feed(first: samples, second: second, rate: rate, heardMs: heardMs) {
                    deliver(part.samples, part.rate, part.heardMs)
                }
                return
            }
            deliver(samples, rate, heardMs)
        }
        return true
    }
}
