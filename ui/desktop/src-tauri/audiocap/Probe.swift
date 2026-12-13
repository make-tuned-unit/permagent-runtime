// Probe.swift — a public-API attempt at the question macOS will not answer: is "System
// Audio Recording" allowed for us?
//
// UNVERIFIED UNTIL A REAL RUN. The idea (from the C1 review): tap our OWN process, play a
// moment of very quiet noise, and see whether non-zero samples come back through the tap.
//   - they come back            -> "granted": a tap of ours does deliver real audio
//   - only zeros, although our noise was rendered and IO cycles ran -> "silent"
//   - anything that prevented the test -> "error"
// What is NOT known: whether macOS gates a tap on one's own process with the same
// permission as a tap on other processes. If own-process taps are always allowed, this says
// "granted" even when the permission is refused; if they are never fed, it says "silent"
// even when it is allowed. Acceptance must run `--probe-system-audio` once with the
// permission allowed and once with it refused before anything trusts the answer. Until
// then the shell should treat `no-system-audio` detail `permission` like `silent-so-far`.
//
// The noise is about -66 dBFS for at most 0.8 s, and the tap is created muted (CATapMuted:
// captured by the tap, not sent to the hardware), which is unconditional and safe because
// this process plays nothing else: nothing should be audible. No noise is made at all if
// the tap's device never ran an IO cycle. Creating a tap can itself raise the system's
// permission prompt, so the shell must only run this on an explicit action by the person,
// never at launch. It is NOT run inside a recording.
//
// Public API only: CATapDescription, AudioHardwareCreateProcessTap, an aggregate device,
// AVAudioEngine with an AVAudioSourceNode.

import AVFoundation
import CoreAudio
import Darwin
import Foundation

@available(macOS 14.4, *)
enum SystemAudioProbe {
    enum Verdict: String {
        case granted, silent, error
    }

    struct Result {
        let verdict: Verdict
        let detail: String
        /// The device our probe was clocked by was running IO when the verdict was read.
        let outputRunning: Bool
    }

    /// Written on the audio threads, read by the probe.
    private final class Counters {
        private let lock = NSLock()
        private var armed = false
        private var rendersWhileArmed = 0
        private var cycles = 0
        private var cyclesWhileArmed = 0
        private var nonZeroCycles = 0

        func arm(_ on: Bool) {
            lock.lock()
            armed = on
            lock.unlock()
        }

        /// Called by the noise source: should it make noise now?
        func noteRender() -> Bool {
            lock.lock()
            defer { lock.unlock() }
            if armed { rendersWhileArmed += 1 }
            return armed
        }

        func noteCycle(nonZero: Bool) {
            lock.lock()
            cycles += 1
            if armed { cyclesWhileArmed += 1 }
            if nonZero { nonZeroCycles += 1 }
            lock.unlock()
        }

        func snapshot() -> (cycles: Int, cyclesWhileArmed: Int, rendersWhileArmed: Int, nonZeroCycles: Int) {
            lock.lock()
            defer { lock.unlock() }
            return (cycles, cyclesWhileArmed, rendersWhileArmed, nonZeroCycles)
        }
    }

    private static func failed(_ detail: String) -> Result {
        Result(verdict: .error, detail: detail, outputRunning: false)
    }

    /// Takes about a second. Blocks the calling thread; may block longer if macOS shows its prompt.
    static func run() -> Result {
        let counters = Counters()

        // 1. something of our own to listen to: an engine that renders zeros until armed
        let engine = AVAudioEngine()
        let hardware = engine.outputNode.outputFormat(forBus: 0)
        guard hardware.sampleRate > 0, hardware.channelCount > 0,
              let noiseFormat = AVAudioFormat(standardFormatWithSampleRate: hardware.sampleRate, channels: 1) else {
            return failed("no-output-format")
        }
        var seed: UInt32 = 0x1234_5678
        let source = AVAudioSourceNode(format: noiseFormat) { _, _, frameCount, audioBufferList -> OSStatus in
            let noisy = counters.noteRender()
            for buffer in UnsafeMutableAudioBufferListPointer(audioBufferList) {
                guard let data = buffer.mData else { continue }
                let samples = data.assumingMemoryBound(to: Float.self)
                let count = min(Int(frameCount), Int(buffer.mDataByteSize) / MemoryLayout<Float>.size)
                for index in 0..<count {
                    if noisy {
                        seed = seed &* 1_664_525 &+ 1_013_904_223
                        samples[index] = (Float(seed >> 8) / 16_777_216 - 0.5) * 0.001
                    } else {
                        samples[index] = 0
                    }
                }
            }
            return noErr
        }
        engine.attach(source)
        engine.connect(source, to: engine.mainMixerNode, format: noiseFormat)
        engine.prepare()
        do {
            try engine.start()
        } catch {
            return failed("engine-start")
        }
        defer { engine.stop() }

        // 2. our own process, as Core Audio knows it
        var ownObject: AudioObjectID?
        for _ in 0..<20 {
            ownObject = HAL.processObject(forPID: getpid())
            if ownObject != nil { break }
            usleep(50_000)
        }
        guard let ownObject else { return failed("no-process-object") }

        // 3. a private tap on ourselves, muted at the hardware for as long as it exists
        let description = CATapDescription(stereoMixdownOfProcesses: [ownObject])
        description.uuid = UUID()
        description.name = "Permagent permission probe"
        description.isPrivate = true
        description.muteBehavior = .muted
        var tap = HAL.unknown
        var status = AudioHardwareCreateProcessTap(description, &tap)
        guard status == noErr, tap != HAL.unknown else { return failed("tap-create-\(status)") }
        defer { _ = AudioHardwareDestroyProcessTap(tap) }

        guard let format = TapPlumbing.format(of: tap) else { return failed("tap-format-unsupported") }
        guard let output = HAL.defaultDevice(kAudioHardwarePropertyDefaultOutputDevice),
              let clockSource = TapPlumbing.clockDevice(for: output) else { return failed("no-output-device") }
        let made = TapPlumbing.makeCaptureDevice(name: "Permagent permission probe",
                                                 tapUUID: description.uuid.uuidString, clockUID: clockSource.uid)
        guard made.status == noErr, made.device != HAL.unknown else { return failed("aggregate-create-\(made.status)") }
        let capture = made.device
        defer { _ = AudioHardwareDestroyAggregateDevice(capture) }
        guard let layout = TapPlumbing.layout(capture: capture, clock: clockSource.device, format: format) else {
            return failed("tap-layout-unknown")
        }

        var created: AudioDeviceIOProcID?
        status = AudioDeviceCreateIOProcIDWithBlock(&created, capture, nil) { _, input, _, _, _ in
            let list = UnsafeMutableAudioBufferListPointer(UnsafeMutablePointer(mutating: input))
            guard let mono = TapBuffers.mono(list, layout: layout) else { return }
            counters.noteCycle(nonZero: !mono.silent)
        }
        guard status == noErr, let proc = created else { return failed("ioproc-\(status)") }
        defer {
            _ = AudioDeviceStop(capture, proc)
            _ = AudioDeviceDestroyIOProcID(capture, proc)
        }
        status = AudioDeviceStart(capture, proc)
        guard status == noErr else { return failed("device-start-\(status)") }

        // 4. once the tap is being read, make the noise and listen for it
        var waited = 0
        while counters.snapshot().cycles < 3, waited < 50 {
            usleep(20_000)
            waited += 1
        }
        // a device that never ran a cycle cannot answer: no noise is made for nothing
        guard counters.snapshot().cycles > 0 else { return failed("no-io-cycles") }
        counters.arm(true)
        waited = 0
        while counters.snapshot().nonZeroCycles == 0, waited < 40 {
            usleep(20_000)
            waited += 1
        }
        counters.arm(false)

        let seen = counters.snapshot()
        let outputRunning = HAL.isRunningSomewhere(clockSource.device)
        if seen.nonZeroCycles > 0 {
            return Result(verdict: .granted, detail: "samples-returned", outputRunning: outputRunning)
        }
        if seen.cyclesWhileArmed < 3 { return failed("no-io-cycles") }
        if seen.rendersWhileArmed == 0 { return failed("nothing-rendered") }
        return Result(verdict: .silent, detail: outputRunning ? "output-running" : "output-idle", outputRunning: outputRunning)
    }
}
