// Track.swift — one side of the meeting ("me" or "them"): a retained lossless file and a live pcm stream.
//
// A track takes float32 audio (one or two channels) at whatever rate its source runs, with the
// part time at which each buffer was heard, and produces
//   - `<name>.m4a` (or `<name>.<part>.m4a`): Apple Lossless (ALAC), 24 bit, at the SOURCE's own
//     rate and channel count (nothing is resampled or mixed down for the archive while the
//     source's format holds), in 5 s movie fragments, so a kill loses at most the last
//     fragment. File time is part time: startup, pauses, device switches and delivery gaps are
//     written out as silence. The file's format is fixed by the first audio that arrives (an
//     m4a cannot change rate or channels half way); if the source later changes, the audio is
//     converted into the file's format at the converter's best quality and a `rate-changed`
//     is reported, as before.
//   - `pcm` lines: 16 kHz mono float32 in frames of exactly 1,600 samples, each tagged with
//     the meeting time of its first sample. Silence that only pads the file is not sent. The
//     mono is the AVERAGE of the channels, resampled by AVAudioConverter at maximum quality.
// Everything a track owns is touched on its own serial queue, so a slow encoder or a long
// stretch of padding on one side never holds up the other side or the commands.
//
// The file-writing technique (AVAssetWriter fed LPCM sample buffers, movie fragments, silence written out rather than left as a timestamp gap, waiting for the
// encoder rather than losing time) follows the yogurt recorder, MIT, © 2026 Frigade; see
// THIRD_PARTY_NOTICES.md.

import AVFoundation
import CoreMedia
import Foundation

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
    /// Channels of the silent file made when nothing was heard (the tap is stereo, the microphone mono).
    private let lateChannels: Int
    /// How long this side's first buffers may be held before delivery (the microphone's input choice):
    /// silence is only written this much further behind the clock, so a held run lands at its own time.
    private let holdMs: Double
    /// Encoder bit depths to try, in order (a parameter so the fallback can be tested).
    private let bitDepths: [Int]

    // the file
    private var writer: AVAssetWriter?
    private var input: AVAssetWriterInput?
    /// Index into `Archive.bitDepths` of the encoder setting in use.
    private var candidateIndex = 0
    private var fileRate: Double = 48_000
    private var fileChannels = 1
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
    /// The stream's input: mono at the source's rate.
    private var sourceFormat: AVAudioFormat?
    /// The file's input: the file's channel count at the source's rate.
    private var fileSource: AVAudioFormat?
    private var toPCM: AVAudioConverter?
    /// nil while the source's rate is the file's: the audio then goes in untouched.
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
    /// Samples beyond full scale (|x| > 1) seen on this side: they clip in the 24-bit archive.
    private var overRange: Int64 = 0

    private let levelLock = NSLock()
    private var levelWindow = LevelWindow()
    private var levelHold = LevelHold()

    private enum OpenResult {
        case opened, exists, noEncoder
    }

    init(name: String, fileName: String, directory: URL, startOffsetMs: Int64, output: Output,
         lateChannels: Int = 1, holdMs: Double = 0, bitDepths: [Int] = Archive.bitDepths) {
        self.lateChannels = lateChannels
        self.holdMs = holdMs
        self.bitDepths = bitDepths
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
    ///
    /// The writer itself is made when the first audio arrives (its rate and channel count are
    /// fixed by the source), so here the file is only checked: not there, and the Apple
    /// Lossless encoder is available. A side that never hears anything still gets a file, a
    /// mono 48 kHz one of silence, after `lateStartMs` or at the end.
    func open() throws {
        if FileManager.default.fileExists(atPath: url.path) { throw TrackError.exists(fileName) }
        guard let probe = try? AVAssetWriter(outputURL: url, fileType: .m4a),
              bitDepths.contains(where: {
                  probe.canApply(outputSettings: Archive.settings(rate: 48_000, channels: 1, bitDepth: $0), forMediaType: .audio)
              }) else { throw TrackError.noEncoder(fileName) }
    }

    /// A side that has heard nothing this long still gets its (silent) file, so a kill leaves it on disk.
    static let lateStartMs: Double = 30_000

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
        append(channels: [samples], rate: rate, heardMs: heardMs)
    }

    /// One or two channels of float32 samples (one array each, equal length) at `rate`, first
    /// heard at part time `heardMs`. Safe from any thread.
    func append(channels: [[Float]], rate: Double, heardMs: Double) {
        queue.async { self.process(channels, labelled: rate, heardMs: heardMs) }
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
            if self.writer == nil {
                guard nowMs >= Track.lateStartMs, self.ensureWriter(rate: 48_000, channels: self.lateChannels) else { return }
            }
            // no run is waiting to restart on a replaced file: the new file only needs its silence
            self.fileReopened = false
            let target = Int64(((nowMs - 2_000 - self.holdMs) * self.fileRate / 1000).rounded())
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
            Log.line("STAT \(self.name) buffers=\(self.buffers) pcmFrames=\(self.pcmFrames) fileSeconds=\(fileSeconds) runs=\(self.runs) gaps=\(self.gaps) rejected=\(self.rejected) conversionErrors=\(self.conversionErrors) overRange=\(self.overRange) fileDroppedFrames=\(self.fileDroppedFrames) fileDead=\(self.fileDead)")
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
            if writer == nil, !fileDead { _ = ensureWriter(rate: 48_000, channels: lateChannels) }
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
    private func openWriter(rate sourceRate: Double, channels: Int, from first: Int) -> OpenResult {
        var index = first
        while index < bitDepths.count {
            let depth = bitDepths[index]
            index += 1
            if FileManager.default.fileExists(atPath: url.path) { return .exists }
            guard let writer = try? AVAssetWriter(outputURL: url, fileType: .m4a) else { continue }
            writer.movieFragmentInterval = CMTime(value: CMTimeValue(Archive.fragmentSeconds), timescale: 1)
            writer.shouldOptimizeForNetworkUse = false
            // the source's own rate; 48 kHz only if the encoder will not take that one
            var rate = Archive.fileRate(forSource: sourceRate)
            var settings = Archive.settings(rate: rate, channels: channels, bitDepth: depth)
            if !writer.canApply(outputSettings: settings, forMediaType: .audio) {
                rate = 48_000
                settings = Archive.settings(rate: rate, channels: channels, bitDepth: depth)
                guard writer.canApply(outputSettings: settings, forMediaType: .audio) else { continue }
            }
            guard let format = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: rate,
                                             channels: AVAudioChannelCount(channels), interleaved: false) else { continue }
            let input = AVAssetWriterInput(mediaType: .audio, outputSettings: settings)
            input.expectsMediaDataInRealTime = true
            guard writer.canAdd(input) else { continue }
            writer.add(input)
            guard writer.startWriting() else {
                if FileExists.isCause(writer.error) { return .exists }
                Log.warn("\(name): Apple Lossless \(depth) bit at \(Int(rate)) Hz would not start: \(describe(writer.error))")
                try? FileManager.default.removeItem(at: url)
                continue
            }
            writer.startSession(atSourceTime: .zero)
            let quiet = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(rate))
            if let quiet, let data = quiet.floatChannelData {
                quiet.frameLength = quiet.frameCapacity
                for channel in 0..<channels { data[channel].update(repeating: 0, count: Int(quiet.frameCapacity)) }
            }
            self.writer = writer
            self.input = input
            self.candidateIndex = index - 1
            self.fileRate = rate
            self.fileChannels = channels
            self.fileFormat = format
            self.silence = quiet
            self.filePts = 0
            // converters are built for one file format
            self.sourceFormat = nil
            self.fileSource = nil
            self.toFile = nil
            Log.info("\(name): writing \(fileName) as Apple Lossless, \(Int(rate)) Hz, \(channels) channel(s), \(depth) bit, \(Archive.fragmentSeconds) s fragments")
            return .opened
        }
        return .noEncoder
    }

    /// The writer, made when the format is known. false (and the file marked failed) when it
    /// could not be made: the stream carries on and the shell is told, as for any file failure.
    private func ensureWriter(rate: Double, channels: Int) -> Bool {
        if writer != nil { return true }
        if fileDead { return false }
        switch openWriter(rate: rate, channels: channels, from: 0) {
        case .opened:
            return true
        case .exists, .noEncoder:
            fileDead = true
            output.send(Message.warn(code: "file-failed", track: name, ms: meetingMs(0)))
            Log.warn("write \(name): \(fileName) could not be started; the pcm stream carries on")
            return false
        }
    }

    /// The writer stopped. In the first ten seconds that is an encoder that accepted its
    /// settings and then refused to run: start again with the next setting (the lost
    /// seconds become silence in the file; the pcm stream had them). Later it is a disk or
    /// encoder failure: keep the fragments already written and stop writing this file.
    private func writerFailed() {
        guard !fileDead else { return }
        let reason = describe(writer?.error)
        let early = filePts < Int64(fileRate * 10)
        let rate = fileRate
        let channels = fileChannels
        writer = nil
        input = nil
        let stoppedAtMs = Double(filePts) / fileRate * 1000
        if early, candidateIndex + 1 < bitDepths.count {
            // this run created the file and has written under ten seconds to it
            try? FileManager.default.removeItem(at: url)
            if case .opened = openWriter(rate: rate, channels: channels, from: candidateIndex + 1) {
                fileReopened = true
                Log.warn("\(name): the first encoder setting failed (\(reason)); started again with the next one")
                return
            }
        }
        fileDead = true
        // said at once, so the shell can restart the helper as a new part and keep retaining audio
        output.send(Message.warn(code: "file-failed", track: name, ms: meetingMs(stoppedAtMs)))
        Log.warn("write \(name): the file writer stopped (\(reason)); \(fileName) keeps what was written and the pcm stream carries on")
    }

    /// The disk is nearly full (see `DiskGuard`): finish this file cleanly now, before a write
    /// fails, and say so as `file-failed` with detail `disk-low`. The stream carries on. The file
    /// is complete up to `ms` but, like any failed file, is not listed in `stopped.files`.
    ///
    /// A side with no writer yet (nothing heard so far) is marked failed at once, so a writer can
    /// not be opened later on a disk that is already low.
    func stopForDisk() {
        queue.async {
            guard !self.fileDead else { return }
            guard let writer = self.writer, let input = self.input, writer.status == .writing else {
                self.fileDead = true
                self.output.send(Message.warn(code: "file-failed", track: self.name, ms: self.meetingMs(0), detail: "disk-low"))
                Log.warn("write \(self.name): the disk is nearly full; \(self.fileName) was not started and the pcm stream carries on")
                return
            }
            let stoppedAtMs = Double(self.filePts) / self.fileRate * 1000
            self.fileDead = true
            input.markAsFinished()
            let done = DispatchSemaphore(value: 0)
            writer.finishWriting { done.signal() }
            _ = done.wait(timeout: .now() + 5)
            self.writer = nil
            self.input = nil
            self.output.send(Message.warn(code: "file-failed", track: self.name, ms: self.meetingMs(stoppedAtMs), detail: "disk-low"))
            Log.warn("write \(self.name): the disk is nearly full; \(self.fileName) was finished at \(Int(stoppedAtMs)) ms and the pcm stream carries on")
        }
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
        let fileReady = fileFormat == nil || (fileSource != nil && (toFile != nil || abs(rate - fileRate) < 0.5))
        if let source = sourceFormat, source.sampleRate == rate, toPCM != nil, fileReady { return }
        sourceFormat = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: rate, channels: 1, interleaved: false)
        fileSource = nil
        toPCM = nil
        toFile = nil
        guard let source = sourceFormat else { return }
        toPCM = Track.streamConverter(fromRate: rate)
        if let fileFormat {
            // at the file's own rate when the source's is that one to within rounding (47,999.7 is 48,000)
            let direct = abs(rate - fileRate) < 0.5
            fileSource = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: direct ? fileRate : rate,
                                       channels: AVAudioChannelCount(fileChannels), interleaved: false)
            // the archive is written as the source delivered it: a converter only if the source's
            // rate is not the file's (the source changed rate after the file was made)
            if abs(rate - fileRate) >= 0.5, let fileSource {
                toFile = AVAudioConverter(from: fileSource, to: fileFormat)
                toFile?.sampleRateConverterQuality = AVAudioQuality.max.rawValue
            }
        }
    }

    /// `channels` as a buffer of `format` (its channel count). One channel into two is copied to both,
    /// two into one is averaged; the source's own count passes through exactly.
    private func makeBuffer(_ format: AVAudioFormat, from channels: [[Float]]) -> AVAudioPCMBuffer? {
        guard let first = channels.first, !first.isEmpty,
              let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(first.count)),
              let data = buffer.floatChannelData else { return nil }
        buffer.frameLength = AVAudioFrameCount(first.count)
        let wanted = Int(format.channelCount)
        let lines: [[Float]]
        if channels.count == wanted {
            lines = channels
        } else if wanted == 1 {
            lines = [Downmix.average(channels)]
        } else {
            lines = (0..<wanted).map { channels[min($0, channels.count - 1)] }
        }
        for channel in 0..<wanted {
            lines[channel].withUnsafeBufferPointer { pointer in
                if let base = pointer.baseAddress { data[channel].update(from: base, count: first.count) }
            }
        }
        return buffer
    }

    /// One buffer through a resampler. The converter keeps its filter state between calls,
    /// so consecutive buffers join without a seam. nil, with the reason, when it failed.
    static func resample(_ converter: AVAudioConverter, _ buffer: AVAudioPCMBuffer) -> (AVAudioPCMBuffer?, NSError?) {
        let ratio = converter.outputFormat.sampleRate / converter.inputFormat.sampleRate
        let capacity = AVAudioFrameCount((Double(buffer.frameLength) * ratio).rounded(.up)) + 512
        guard let out = AVAudioPCMBuffer(pcmFormat: converter.outputFormat, frameCapacity: capacity) else { return (nil, nil) }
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
        return status == .error ? (nil, failure) : (out, nil)
    }

    /// The live stream's converter, as production builds it: mono at `rate` to 16 kHz mono, best quality.
    static func streamConverter(fromRate rate: Double) -> AVAudioConverter? {
        guard let source = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: rate, channels: 1, interleaved: false),
              let target = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: Wire.pcmRate, channels: 1, interleaved: false),
              let converter = AVAudioConverter(from: source, to: target) else { return nil }
        Archive.configure(streamConverter: converter)
        return converter
    }

    private func convert(_ converter: AVAudioConverter, _ buffer: AVAudioPCMBuffer) -> AVAudioPCMBuffer? {
        let (out, failure) = Track.resample(converter, buffer)
        if out == nil {
            conversionErrors += 1
            if conversionErrors <= 3 { Log.warn("\(name): resampling failed: \(describe(failure))") }
        }
        return out
    }

    /// Samples beyond full scale seen so far (after `settle`: the whole part).
    func overRangeCount() -> Int64 { queue.sync { overRange } }

    /// Waits until everything handed to `append` so far has been processed (for tests).
    func barrier() { queue.sync {} }

    private func process(_ channels: [[Float]], labelled: Double, heardMs: Double) {
        guard !finished, let length = channels.first?.count, length > 0,
              channels.count <= 2, channels.allSatisfy({ $0.count == length }) else { return }
        // the stream's mono is the average of the channels; the file keeps them as they are
        let samples = Downmix.average(channels)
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
        for channel in channels { overRange += Int64(channel.reduce(0) { $0 + (abs($1) > 1 ? 1 : 0) }) }
        if !heardSound, channels.contains(where: { $0.contains(where: { $0 != 0 }) }) { heardSound = true }

        // the file's format is the first audio's: its rate and channel count
        if writer == nil, !fileDead { _ = ensureWriter(rate: rate, channels: channels.count) }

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

        guard let source = sourceFormat, let buffer = makeBuffer(source, from: [samples]) else {
            rejected += 1
            return
        }

        if !fileDead, !fileReopened, let fileSource, let direct = makeBuffer(fileSource, from: channels) {
            if let converter = toFile {
                if let converted = convert(converter, direct), converted.frameLength > 0 { writeFile(converted) }
            } else {
                writeFile(direct)
            }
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
