// Track.swift — one side of the meeting ("me" or "them"): a retained AAC file and a live pcm stream.
//
// A track takes mono float32 audio at whatever rate its source runs, with the part time
// at which each buffer was heard, and produces
//   - `<name>.m4a` (or `<name>.<part>.m4a`): AAC mono in 5 s movie fragments, so a kill
//     loses at most the last fragment. File time is part time: startup, pauses, device
//     switches and delivery gaps are written out as silence.
//   - `pcm` lines: 16 kHz mono float32 in frames of exactly 1,600 samples, each tagged with
//     the meeting time of its first sample. Silence that only pads the file is not sent.
// Everything a track owns is touched on its own serial queue, so a slow encoder or a long
// stretch of padding on one side never holds up the other side or the commands.
//
// The file-writing technique (AVAssetWriter fed LPCM sample buffers, HE-AAC first, movie
// fragments, silence written out rather than left as a timestamp gap, waiting for the
// encoder rather than losing time) follows the yogurt recorder, MIT, © 2026 Frigade; see
// THIRD_PARTY_NOTICES.md.

import AVFoundation
import CoreMedia
import Foundation

struct EncoderCandidate {
    let label: String
    let formatID: AudioFormatID
    let sampleRate: Double
    let bitRate: Int

    /// Tried in order; the first one AVAssetWriter accepts and starts is used, and the choice
    /// is logged. 32 kb/s, because these files are what a later, better transcription reads:
    /// about 14 MB an hour a side. HE-AAC where the Mac's encoder takes it at that rate (some
    /// only offer it at 32 kHz), else AAC-LC, which every Mac has.
    static let ladder: [EncoderCandidate] = [
        EncoderCandidate(label: "he-aac", formatID: kAudioFormatMPEG4AAC_HE, sampleRate: 48_000, bitRate: 32_000),
        EncoderCandidate(label: "he-aac", formatID: kAudioFormatMPEG4AAC_HE, sampleRate: 32_000, bitRate: 32_000),
        EncoderCandidate(label: "aac-lc", formatID: kAudioFormatMPEG4AAC, sampleRate: 48_000, bitRate: 32_000),
        EncoderCandidate(label: "aac-lc", formatID: kAudioFormatMPEG4AAC, sampleRate: 48_000, bitRate: 48_000),
        EncoderCandidate(label: "aac-lc", formatID: kAudioFormatMPEG4AAC, sampleRate: 48_000, bitRate: 64_000),
    ]

    var settings: [String: Any] {
        [AVFormatIDKey: formatID, AVSampleRateKey: sampleRate, AVNumberOfChannelsKey: 1, AVEncoderBitRateKey: bitRate]
    }
}

enum TrackError: Error {
    /// The file is already there. Retained audio is never overwritten: a restart must use `--part`.
    case exists(String)
    case noEncoder(String)
}

final class Track {
    let name: String
    let fileName: String

    private let url: URL
    private let startOffsetMs: Int64
    private let output: Output
    private let queue: DispatchQueue

    // the file
    private var writer: AVAssetWriter?
    private var input: AVAssetWriterInput?
    private var candidateIndex = 0
    private var fileRate: Double = 48_000
    private var fileFormat: AVAudioFormat?
    private var silence: AVAudioPCMBuffer?
    /// Samples written so far: the file's length, at `fileRate`.
    private var filePts: Int64 = 0
    private var fileDead = false
    /// The writer was replaced after an early failure: the next buffer starts a new run on the new file.
    private var fileReopened = false
    private var runFileStartPts: Int64 = 0
    private var runFileFrames: Int64 = 0

    // the stream
    private let pcmFormat = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: Wire.pcmRate, channels: 1, interleaved: false)
    private var sourceFormat: AVAudioFormat?
    private var toPCM: AVAudioConverter?
    private var toFile: AVAudioConverter?
    private var slicer = FrameSlicer(frameSamples: Wire.frameSamples)
    private var timeline = RunTimeline()
    private var runPCMSamples: Int64 = 0
    /// Part time the pcm stream has been sent up to (the end of the last frame).
    private var pcmEndMs: Double = 0
    private var estimator = RateEstimator()
    private var relabel: (labelled: Double, actual: Double)?
    private var paused = false
    private var finished = false
    /// The source was rebuilt after audio had been flowing: report the hole when audio comes back.
    private var gapPending = false
    /// A non-zero sample has been recorded on this side.
    private var heardSound = false

    // counts for stderr
    private var buffers = 0
    private var pcmFrames = 0
    private var runs = 0
    private var gaps = 0
    private var rejected = 0
    private var conversionErrors = 0
    private var fileDroppedFrames: Int64 = 0

    private let levelLock = NSLock()
    private var levelWindow = LevelWindow()
    private var levelHold = LevelHold()

    private enum OpenResult {
        case opened, exists, noEncoder
    }

    init(name: String, fileName: String, directory: URL, startOffsetMs: Int64, output: Output) {
        self.name = name
        self.fileName = fileName
        self.url = directory.appendingPathComponent(fileName)
        self.startOffsetMs = startOffsetMs
        self.output = output
        self.queue = DispatchQueue(label: "ai.permagent.audiocap.track.\(name)")
    }

    // MARK: lifecycle (called by the recorder)

    /// Opens the file. Called once, before `ready`. A file that is already there is never
    /// touched: AVAssetWriter refuses to write over one, and when it refuses for that reason
    /// nothing is deleted (see `openWriter`).
    func open() throws {
        switch openWriter(from: 0) {
        case .opened: return
        case .exists: throw TrackError.exists(fileName)
        case .noEncoder: throw TrackError.noEncoder(fileName)
        }
    }

    /// This side will not be kept (startup failed after the file was opened, or the only
    /// side asked for was refused): stop, and remove the file this run created.
    func discard() {
        queue.sync {
            finished = true
            let created = writer != nil
            writer?.cancelWriting()
            writer = nil
            input = nil
            fileDead = true
            if created { try? FileManager.default.removeItem(at: url) }
        }
    }

    /// Mono float32 samples at `rate`, first heard at part time `heardMs`. Safe from any thread.
    func append(_ samples: [Float], rate: Double, heardMs: Double) {
        queue.async { self.process(samples, labelled: rate, heardMs: heardMs) }
    }

    func setPaused(_ pause: Bool) {
        queue.async {
            guard !self.finished, self.paused != pause else { return }
            self.paused = pause
            self.endRun()
            self.timeline.invalidate()
            self.levelLock.lock()
            self.levelWindow.clear()
            self.levelHold.reset()
            self.levelLock.unlock()
        }
    }

    /// The source stopped and will be rebuilt: the next buffer starts a new run, and the
    /// time until then is silence in the file. `reportGap` false is for a rebuild made while
    /// nothing but digital silence has ever arrived: there is no audio for a hole to be in.
    func resync(reportGap: Bool = true) {
        queue.async {
            guard !self.finished else { return }
            if self.timeline.hasRun, reportGap { self.gapPending = true }
            self.endRun()
            self.timeline.invalidate()
            self.estimator.reset()
            self.relabel = nil
        }
    }

    /// Once a second, from the recorder's health timer. A side with nothing arriving (a
    /// microphone that is refused or will not start, a paused recording, an application that
    /// has not appeared yet) still gets its silence written as time passes, to two seconds
    /// behind the clock. So a kill leaves that side's fragments on disk too, and stopping
    /// never has to encode a whole meeting of silence in one go.
    func keepUp(nowMs: Double) {
        queue.async {
            guard !self.finished, !self.fileDead, !self.timeline.hasRun else { return }
            // no run is waiting to restart on a replaced file: the new file only needs its silence
            self.fileReopened = false
            let target = Int64(((nowMs - 2_000) * self.fileRate / 1000).rounded())
            if target > self.filePts { self.pad(to: target) }
        }
    }

    /// 0..1 over what arrived since the last call. A tick that falls between two buffers
    /// shows the last value once instead of dropping to 0 (LevelHold).
    func takeLevel() -> Double {
        levelLock.lock()
        defer { levelLock.unlock() }
        return levelHold.next(levelWindow.take())
    }

    func logCounts() {
        queue.async {
            let fileSeconds = Int(Double(self.filePts) / self.fileRate)
            Log.line("STAT \(self.name) buffers=\(self.buffers) pcmFrames=\(self.pcmFrames) fileSeconds=\(fileSeconds) runs=\(self.runs) gaps=\(self.gaps) rejected=\(self.rejected) conversionErrors=\(self.conversionErrors) fileDroppedFrames=\(self.fileDroppedFrames) fileDead=\(self.fileDead)")
        }
    }

    /// Stops taking audio and sends what is left of the stream. Returns how long the file is,
    /// in part ms, and whether any non-silent audio was recorded on this side.
    func settle() -> (endMs: Double, captured: Bool) {
        queue.sync { () -> (endMs: Double, captured: Bool) in
            if !finished {
                finished = true
                endRun()
                timeline.invalidate()
            }
            fileReopened = false
            return (Double(filePts) / fileRate * 1000, heardSound)
        }
    }

    /// Pads the file with silence up to `padToMs` and finishes it. false when the file did not finish cleanly.
    func finish(padToMs: Double) -> Bool {
        queue.sync { () -> Bool in
            guard !fileDead, let writer, let input, writer.status == .writing else { return false }
            pad(to: Int64((padToMs * fileRate / 1000).rounded()))
            guard !fileDead, writer.status == .writing else { return false }
            guard filePts > 0 else {
                writer.cancelWriting()
                return false
            }
            input.markAsFinished()
            let done = DispatchSemaphore(value: 0)
            writer.finishWriting { done.signal() }
            if done.wait(timeout: .now() + 20) == .timedOut {
                Log.warn("\(name): the file did not finish within 20 s; its fragments up to the last few seconds are on disk")
                return false
            }
            guard writer.status == .completed else {
                Log.warn("\(name): the file did not finish: \(describe(writer.error))")
                return false
            }
            Log.info("\(name): \(fileName) finished, \(Int(Double(filePts) / fileRate * 1000)) ms")
            return true
        }
    }

    // MARK: the file writer

    /// NEVER OVERWRITE. AVAssetWriter cannot write to a path that exists, so the file cannot
    /// be created exclusively up front and handed to it. Instead: a path that is there before
    /// a start is refused, and a start that fails BECAUSE the file is there (FileExists) is
    /// refused without deleting anything. Only a start that failed for another reason has
    /// its own leftover removed before the next encoder is tried. The window that remains:
    /// a writer that failed for another reason without creating the file, and a second
    /// helper creating that very path in the instant before the cleanup. That needs two
    /// helpers started on the same folder and part within the same millisecond.
    private func openWriter(from first: Int) -> OpenResult {
        var index = first
        while index < EncoderCandidate.ladder.count {
            let candidate = EncoderCandidate.ladder[index]
            index += 1
            if FileManager.default.fileExists(atPath: url.path) { return .exists }
            guard let format = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: candidate.sampleRate,
                                             channels: 1, interleaved: false),
                  let writer = try? AVAssetWriter(outputURL: url, fileType: .m4a) else { continue }
            writer.movieFragmentInterval = CMTime(value: 5, timescale: 1)
            writer.shouldOptimizeForNetworkUse = false
            let settings = candidate.settings
            guard writer.canApply(outputSettings: settings, forMediaType: .audio) else { continue }
            let input = AVAssetWriterInput(mediaType: .audio, outputSettings: settings)
            input.expectsMediaDataInRealTime = true
            guard writer.canAdd(input) else { continue }
            writer.add(input)
            guard writer.startWriting() else {
                if FileExists.isCause(writer.error) { return .exists }
                Log.warn("\(name): \(candidate.label) at \(Int(candidate.sampleRate)) Hz would not start: \(describe(writer.error))")
                try? FileManager.default.removeItem(at: url)
                continue
            }
            writer.startSession(atSourceTime: .zero)
            let quiet = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(candidate.sampleRate))
            if let quiet, let channel = quiet.floatChannelData {
                quiet.frameLength = quiet.frameCapacity
                channel[0].update(repeating: 0, count: Int(quiet.frameCapacity))
            }
            self.writer = writer
            self.input = input
            self.candidateIndex = index - 1
            self.fileRate = candidate.sampleRate
            self.fileFormat = format
            self.silence = quiet
            self.filePts = 0
            // converters are built for one file rate
            self.sourceFormat = nil
            self.toFile = nil
            Log.info("\(name): writing \(fileName) as \(candidate.label), \(Int(candidate.sampleRate)) Hz mono, \(candidate.bitRate) b/s, 5 s fragments")
            return .opened
        }
        return .noEncoder
    }

    /// The writer stopped. In the first ten seconds that is an encoder that accepted its
    /// settings and then refused to run: start again with the next candidate (the lost
    /// seconds become silence in the file; the pcm stream had them). Later it is a disk or
    /// encoder failure: keep the fragments already written and stop writing this file.
    private func writerFailed() {
        guard !fileDead else { return }
        let reason = describe(writer?.error)
        let early = filePts < Int64(fileRate * 10)
        writer = nil
        input = nil
        let stoppedAtMs = Double(filePts) / fileRate * 1000
        if early, candidateIndex + 1 < EncoderCandidate.ladder.count {
            // this run created the file and has written under ten seconds to it
            try? FileManager.default.removeItem(at: url)
            if case .opened = openWriter(from: candidateIndex + 1) {
                fileReopened = true
                Log.warn("\(name): the first encoder failed (\(reason)); started again with the next one")
                return
            }
        }
        fileDead = true
        // said at once, so the shell can restart the helper as a new part and keep retaining audio
        output.send(Message.warn(code: "file-failed", track: name, ms: meetingMs(stoppedAtMs)))
        Log.warn("write \(name): the file writer stopped (\(reason)); \(fileName) keeps what was written and the pcm stream carries on")
    }

    private func makeSampleBuffer(_ buffer: AVAudioPCMBuffer, pts: Int64) -> CMSampleBuffer? {
        let scale = CMTimeScale(fileRate)
        var timing = CMSampleTimingInfo(duration: CMTime(value: 1, timescale: scale),
                                        presentationTimeStamp: CMTime(value: pts, timescale: scale),
                                        decodeTimeStamp: .invalid)
        var sample: CMSampleBuffer?
        let created = CMSampleBufferCreate(
            allocator: kCFAllocatorDefault, dataBuffer: nil, dataReady: false,
            makeDataReadyCallback: nil, refcon: nil,
            formatDescription: buffer.format.formatDescription,
            sampleCount: CMItemCount(buffer.frameLength),
            sampleTimingEntryCount: 1, sampleTimingArray: &timing,
            sampleSizeEntryCount: 0, sampleSizeArray: nil, sampleBufferOut: &sample)
        guard created == noErr, let sample else { return nil }
        let filled = CMSampleBufferSetDataBufferFromAudioBufferList(
            sample, blockBufferAllocator: kCFAllocatorDefault, blockBufferMemoryAllocator: kCFAllocatorDefault,
            flags: 0, bufferList: buffer.audioBufferList)
        return filled == noErr ? sample : nil
    }

    /// One buffer at `fileRate` onto the end of the file. false when it was not written.
    private func appendToFile(_ buffer: AVAudioPCMBuffer) -> Bool {
        let frames = Int64(buffer.frameLength)
        guard frames > 0 else { return true }
        guard let writer, let input, writer.status == .writing else {
            writerFailed()
            return false
        }
        guard let sample = makeSampleBuffer(buffer, pts: filePts) else {
            fileDroppedFrames += frames
            return false
        }
        // a burst of padding can outpace the encoder for a moment: wait for it (up to 1 s) rather than lose time
        var waits = 0
        while !input.isReadyForMoreMediaData, waits < 200, writer.status == .writing {
            usleep(5_000)
            waits += 1
        }
        if input.isReadyForMoreMediaData, input.append(sample) {
            filePts += frames
            return true
        }
        if writer.status != .writing {
            writerFailed()
        } else {
            fileDroppedFrames += frames
        }
        return false
    }

    /// Silence up to a point on the file's timeline.
    private func pad(to target: Int64) {
        var stalls = 0
        while filePts < target, !fileDead, !fileReopened, stalls < 3 {
            guard let silence else { return }
            let frames = min(Int64(silence.frameCapacity), target - filePts)
            silence.frameLength = AVAudioFrameCount(frames)
            if !appendToFile(silence) { stalls += 1 }
        }
    }

    /// Converted audio for the file. Its place is counted from the run's start, so a buffer
    /// the encoder had to skip leaves a hole that the next write fills with silence: the
    /// file never slides early.
    private func writeFile(_ buffer: AVAudioPCMBuffer) {
        let target = runFileStartPts + runFileFrames
        runFileFrames += Int64(buffer.frameLength)
        if filePts < target { pad(to: target) }
        guard !fileDead, !fileReopened else { return }
        _ = appendToFile(buffer)
    }

    // MARK: the stream

    private func meetingMs(_ partMs: Double) -> Int64 {
        startOffsetMs + Int64(partMs.rounded())
    }

    private func emitFrame(_ frame: [Float]) {
        guard let base = timeline.baseMs else { return }
        let startMs = base + Double(runPCMSamples) / Wire.pcmRate * 1000
        runPCMSamples += Int64(frame.count)
        pcmEndMs = base + Double(runPCMSamples) / Wire.pcmRate * 1000
        pcmFrames += 1
        output.send(Message.pcm(track: name, ms: meetingMs(startMs), samples: frame), kind: .pcm)
    }

    /// The current run is over: send its unfinished frame (filled up with silence) and clear the resamplers.
    private func endRun() {
        guard timeline.hasRun else { return }
        if let last = slicer.flush() { emitFrame(last) }
        toPCM?.reset()
        toFile?.reset()
    }

    private func prepareConverters(rate: Double) {
        if let source = sourceFormat, source.sampleRate == rate, toPCM != nil, toFile != nil || fileFormat == nil { return }
        sourceFormat = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: rate, channels: 1, interleaved: false)
        toPCM = nil
        toFile = nil
        guard let source = sourceFormat else { return }
        if let pcmFormat {
            toPCM = AVAudioConverter(from: source, to: pcmFormat)
            toPCM?.sampleRateConverterQuality = AVAudioQuality.high.rawValue
        }
        if let fileFormat {
            toFile = AVAudioConverter(from: source, to: fileFormat)
            toFile?.sampleRateConverterQuality = AVAudioQuality.high.rawValue
        }
    }

    /// One buffer through a resampler. The converter keeps its filter state between calls,
    /// so consecutive buffers join without a seam.
    private func convert(_ converter: AVAudioConverter, _ buffer: AVAudioPCMBuffer) -> AVAudioPCMBuffer? {
        let ratio = converter.outputFormat.sampleRate / converter.inputFormat.sampleRate
        let capacity = AVAudioFrameCount((Double(buffer.frameLength) * ratio).rounded(.up)) + 512
        guard let out = AVAudioPCMBuffer(pcmFormat: converter.outputFormat, frameCapacity: capacity) else { return nil }
        var supplied = false
        var failure: NSError?
        let status = converter.convert(to: out, error: &failure) { _, inputStatus in
            if supplied {
                inputStatus.pointee = .noDataNow
                return nil
            }
            supplied = true
            inputStatus.pointee = .haveData
            return buffer
        }
        if status == .error {
            conversionErrors += 1
            if conversionErrors <= 3 { Log.warn("\(name): resampling failed: \(describe(failure))") }
            return nil
        }
        return out
    }

    private func process(_ samples: [Float], labelled: Double, heardMs: Double) {
        guard !finished, !samples.isEmpty else { return }
        guard labelled >= 4_000, labelled <= 384_000, heardMs.isFinite else {
            rejected += 1
            return
        }
        buffers += 1

        // the label is checked against what really arrives, paused or not
        var rate = labelled
        if let known = relabel, known.labelled == labelled {
            rate = known.actual
            // the correction is itself kept under watch, so a wrong one does not last
            if let again = estimator.observe(heardMs: heardMs, frames: samples.count, labelled: known.actual) {
                relabel = (labelled, again)
                rate = again
                Log.warn("\(name): the source now delivers about \(Int(again)) Hz; using \(Int(again)) Hz")
            }
        } else if let actual = estimator.observe(heardMs: heardMs, frames: samples.count, labelled: labelled) {
            relabel = (labelled, actual)
            rate = actual
            Log.warn("\(name): the source says \(Int(labelled)) Hz but delivers about \(Int(actual)) Hz; using \(Int(actual)) Hz")
        }
        if paused { return }
        if !heardSound, samples.contains(where: { $0 != 0 }) { heardSound = true }

        if fileReopened {
            fileReopened = false
            endRun()
            timeline.invalidate()
        }

        if let cause = timeline.cause(heardMs: heardMs, rate: rate) {
            let previousEnd = timeline.expectedMs
            endRun()
            let floorMs = max(pcmEndMs, Double(filePts) / fileRate * 1000)
            let base = timeline.begin(heardMs: heardMs, rate: rate, floorMs: floorMs)
            runPCMSamples = 0
            runFileStartPts = max(filePts, Int64((base * fileRate / 1000).rounded()))
            runFileFrames = 0
            prepareConverters(rate: rate)
            runs += 1
            let holeStartMs = previousEnd ?? pcmEndMs
            switch cause {
            case .deliveryGap:
                gaps += 1
                output.send(Message.warn(code: "gap", track: name, ms: meetingMs(holeStartMs)))
                Log.info("\(name): delivery gap, \(Int(base - holeStartMs)) ms written as silence")
            case .lag:
                // small losses that added up; corrected quietly so the file stays on meeting time
                gaps += 1
                Log.info("\(name): \(Int(base - holeStartMs)) ms behind the clock, written as silence")
            case .rateChange:
                output.send(Message.warn(code: "rate-changed", track: name, ms: meetingMs(base)))
                Log.info("\(name): sample rate is now \(Int(rate)) Hz")
            case .start, .resume:
                if gapPending {
                    gaps += 1
                    output.send(Message.warn(code: "gap", track: name, ms: meetingMs(pcmEndMs)))
                }
                Log.info("\(name): audio from \(Int(base)) ms at \(Int(rate)) Hz")
            }
            gapPending = false
        }
        timeline.advance(heardMs: heardMs, frames: samples.count)

        guard let source = sourceFormat,
              let buffer = AVAudioPCMBuffer(pcmFormat: source, frameCapacity: AVAudioFrameCount(samples.count)),
              let channel = buffer.floatChannelData else {
            rejected += 1
            return
        }
        buffer.frameLength = AVAudioFrameCount(samples.count)
        samples.withUnsafeBufferPointer { pointer in
            if let base = pointer.baseAddress { channel[0].update(from: base, count: samples.count) }
        }

        if !fileDead, !fileReopened, let converter = toFile,
           let converted = convert(converter, buffer), converted.frameLength > 0 {
            writeFile(converted)
        }
        if let converter = toPCM, let converted = convert(converter, buffer), converted.frameLength > 0,
           let data = converted.floatChannelData {
            let chunk = Array(UnsafeBufferPointer(start: data[0], count: Int(converted.frameLength)))
            levelLock.lock()
            levelWindow.add(chunk)
            levelLock.unlock()
            for frame in slicer.push(chunk) { emitFrame(frame) }
        }
    }
}
