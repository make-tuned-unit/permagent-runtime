// SelfTestArchive.swift — the lossless archive, checked by writing real files.
//
// Signals are synthesised in memory and written through the production `Track`; the files are
// read back with AVAudioFile. No audio device, no permission. Everything is written under one
// unique temporary folder that is removed afterwards.

import AVFoundation
import Foundation

extension SelfTest {
    /// 24-bit grid: every value is k / 2^23, exactly representable as float32 and as 24-bit PCM.
    private static func grid(_ k: Int) -> Float { Float(k) / 8_388_608 }

    private static func stereoSignal(frames: Int, from start: Int = 0) -> [[Float]] {
        var left = [Float](repeating: 0, count: frames)
        var right = [Float](repeating: 0, count: frames)
        for index in 0..<frames {
            let t = Double(start + index) / 48_000
            left[index] = grid(Int((sin(2 * .pi * 440 * t) * 0.6 * 8_388_607).rounded()))
            right[index] = grid(Int((sin(2 * .pi * 1_333 * t + 1) * 0.3 * 8_388_607).rounded()))
        }
        return [left, right]
    }

    private static func read(_ url: URL) -> (format: AVAudioFormat, channels: [[Float]])? {
        guard let file = try? AVAudioFile(forReading: url, commonFormat: .pcmFormatFloat32, interleaved: false),
              file.length > 0,
              let buffer = AVAudioPCMBuffer(pcmFormat: file.processingFormat, frameCapacity: AVAudioFrameCount(file.length)),
              (try? file.read(into: buffer)) != nil, let data = buffer.floatChannelData else { return nil }
        let count = Int(buffer.frameLength)
        let channels = (0..<Int(file.processingFormat.channelCount)).map {
            Array(UnsafeBufferPointer(start: data[$0], count: count))
        }
        return (file.fileFormat, channels)
    }

    private static func isAppleLossless(_ format: AVAudioFormat, rate: Double, channels: Int, bits24: Bool = true) -> Bool {
        let description = format.streamDescription.pointee
        // kAppleLosslessFormatFlag_24BitSourceData is 3
        return description.mFormatID == kAudioFormatAppleLossless && description.mSampleRate == rate
            && Int(description.mChannelsPerFrame) == channels && (!bits24 || description.mFormatFlags == 3)
    }

    /// Feeds `channels` in 100 ms chunks starting at part time `startMs`.
    private static func feed(_ track: Track, _ channels: [[Float]], rate: Double, startMs: Double) {
        let chunk = Int(rate / 10)
        var offset = 0
        while offset < channels[0].count {
            let end = min(offset + chunk, channels[0].count)
            track.append(channels: channels.map { Array($0[offset..<end]) }, rate: rate,
                         heardMs: startMs + Double(offset) / rate * 1000)
            offset = end
        }
    }

    private static func rms(_ values: ArraySlice<Float>) -> Double {
        guard !values.isEmpty else { return 0 }
        return (values.reduce(0.0) { $0 + Double($1) * Double($1) } / Double(values.count)).squareRoot()
    }

    static func checkArchive(_ c: Checker) {
        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("permagent-audiocap-selftest-\(UUID().uuidString)", isDirectory: true)
        guard (try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)) != nil else {
            c.check("archive: a temporary folder could be made", false)
            return
        }
        defer { try? FileManager.default.removeItem(at: folder) }
        let output = Output()

        func track(_ file: String) -> Track {
            Track(name: "me", fileName: file, directory: folder, startOffsetMs: 0, output: output)
        }
        /// Settle and finish a track; true when it finished cleanly.
        func close(_ track: Track) -> Bool {
            let end = track.settle().endMs
            return track.finish(padToMs: end)
        }

        // stereo 48 kHz: exact after 24-bit quantisation, in Apple Lossless, both channels distinct
        let stereo = stereoSignal(frames: 48_000 * 3)
        let a = track("stereo.m4a")
        do { try a.open() } catch { c.check("archive: open", false) }
        feed(a, stereo, rate: 48_000, startMs: 0)
        c.check("archive: stereo file finished", close(a))
        if let back = read(folder.appendingPathComponent("stereo.m4a")) {
            c.check("archive: stereo is Apple Lossless, 48 kHz, 2 channels, 24 bit", isAppleLossless(back.format, rate: 48_000, channels: 2))
            c.check("archive: stereo length is exact", back.channels.count == 2 && back.channels[0].count == stereo[0].count)
            c.check("archive: stereo samples are exact", back.channels == stereo)
            c.check("archive: the two channels were kept apart", back.channels.count == 2 && back.channels[0] != back.channels[1])
        } else {
            c.check("archive: stereo file reads back", false)
        }

        // mono 48 kHz, and a 44.1 kHz microphone followed at its own rate (no resampling for the archive)
        let mono = [stereoSignal(frames: 48_000 * 2)[0]]
        let b = track("mono.m4a")
        try? b.open()
        feed(b, mono, rate: 48_000, startMs: 0)
        _ = close(b)
        if let back = read(folder.appendingPathComponent("mono.m4a")) {
            c.check("archive: mono is Apple Lossless, 48 kHz, 1 channel, 24 bit", isAppleLossless(back.format, rate: 48_000, channels: 1))
            c.check("archive: mono samples are exact", back.channels == mono)
        } else {
            c.check("archive: mono file reads back", false)
        }
        let low = [Array(mono[0][0..<44_100])]
        let d = track("rate441.m4a")
        try? d.open()
        feed(d, low, rate: 44_100, startMs: 0)
        _ = close(d)
        if let back = read(folder.appendingPathComponent("rate441.m4a")) {
            c.check("archive: a 44.1 kHz source is written at 44.1 kHz, untouched", isAppleLossless(back.format, rate: 44_100, channels: 1) && back.channels == low)
        } else {
            c.check("archive: 44.1 kHz file reads back", false)
        }

        // a float signal that is NOT on the 24-bit grid is within one 24-bit step
        var wild = [Float](repeating: 0, count: 48_000)
        for index in 0..<wild.count {
            let fast: Double = sin(Double(index) * 0.0371) * 0.8
            let slow: Double = sin(Double(index) * 0.00173) * 0.1
            wild[index] = Float(fast + slow)
        }
        let e = track("wild.m4a")
        try? e.open()
        feed(e, [wild], rate: 48_000, startMs: 0)
        _ = close(e)
        if let back = read(folder.appendingPathComponent("wild.m4a")), back.channels.count == 1, back.channels[0].count == wild.count {
            var worst: Float = 0
            for index in 0..<wild.count { worst = max(worst, abs(back.channels[0][index] - wild[index])) }
            c.check("archive: arbitrary float is within one 24-bit step", worst <= 1.0 / 8_388_608 + 1e-9)
        } else {
            c.check("archive: arbitrary float reads back", false)
        }

        // a delivery gap is written as silence, so the side stays on meeting time
        let burst = stereoSignal(frames: 48_000)
        let g = track("gap.m4a")
        try? g.open()
        feed(g, burst, rate: 48_000, startMs: 0)
        feed(g, burst, rate: 48_000, startMs: 2_000)
        _ = close(g)
        if let back = read(folder.appendingPathComponent("gap.m4a")), back.channels.count == 2 {
            let left = back.channels[0]
            c.check("archive: the gap keeps both bursts on meeting time", left.count == 48_000 * 3)
            c.check("archive: the gap is silence", left.count == 48_000 * 3 && left[48_000..<96_000].allSatisfy { $0 == 0 })
            c.check("archive: audio after the gap is exact", left.count == 48_000 * 3 && Array(left[96_000..<144_000]) == burst[0])
        } else {
            c.check("archive: gap file reads back", false)
        }

        // a side that heard nothing still ends padded to the same length, mono 48 kHz, silent
        let quiet = track("quiet.m4a")
        try? quiet.open()
        c.check("archive: a silent side finishes", quiet.finish(padToMs: 2_000))
        if let back = read(folder.appendingPathComponent("quiet.m4a")) {
            c.check("archive: a silent side is 2 s of silence", back.channels.count == 1 && back.channels[0].count == 96_000
                    && back.channels[0].allSatisfy { $0 == 0 })
        } else {
            c.check("archive: silent file reads back", false)
        }

        // an existing file is never overwritten
        let again = track("stereo.m4a")
        var refused = false
        do { try again.open() } catch TrackError.exists { refused = true } catch {}
        c.check("archive: an existing file is refused", refused)

        // crash tolerance: while a file is still being written (never finished), a copy of what is
        // on disk plays, up to the last fragment
        let long = stereoSignal(frames: 48_000 * 16)
        let k = track("crash.m4a")
        try? k.open()
        feed(k, long, rate: 48_000, startMs: 0)
        k.barrier()
        Thread.sleep(forTimeInterval: 1)
        let copy = folder.appendingPathComponent("crash-copy.m4a")
        try? FileManager.default.copyItem(at: folder.appendingPathComponent("crash.m4a"), to: copy)
        if let back = read(copy), back.channels.count == 2 {
            let have = back.channels[0].count
            c.check("archive: a copy of a file never finished (no kill here) plays to within 6 s of 16 s", have >= 48_000 * 10)
            c.check("archive: the recovered part is exact", have <= long[0].count && Array(back.channels[0][0..<have]) == Array(long[0][0..<have])
                    && Array(back.channels[1][0..<have]) == Array(long[1][0..<have]))
        } else {
            c.check("archive: a file that was never finished plays", false)
        }
        _ = close(k)

        // the disk guard finishes a file cleanly, with everything up to that point in it
        let full = track("disk.m4a")
        try? full.open()
        feed(full, stereo, rate: 48_000, startMs: 0)
        full.barrier()
        full.stopForDisk()
        full.barrier()
        feed(full, stereo, rate: 48_000, startMs: 3_000)
        full.barrier()
        let diskEnd = full.settle().endMs
        c.check("archive: stopping for the disk keeps the length written so far", abs(diskEnd - 3_000) < 1)
        c.check("archive: a file stopped for the disk is not reported as finished", !full.finish(padToMs: diskEnd))
        if let back = read(folder.appendingPathComponent("disk.m4a")) {
            c.check("archive: a file stopped for the disk is complete and exact", back.channels == stereo)
        } else {
            c.check("archive: the file stopped for the disk reads back", false)
        }
        c.check("archive: disk floor is below the shell's 512 MiB", DiskGuard.floorBytes < 512 * 1_048_576)
        c.check("archive: disk guard", DiskGuard.shouldStop(freeBytes: 100 * 1_048_576) && !DiskGuard.shouldStop(freeBytes: 200 * 1_048_576)
                && !DiskGuard.shouldStop(freeBytes: nil))
        c.check("archive: free space can be read", (DiskGuard.freeBytes(at: folder.path) ?? 0) > 0)
        c.check("json: file-failed for the disk", Message.warn(code: "file-failed", track: "me", ms: 3_000, detail: "disk-low")
            == #"{"t":"warn","code":"file-failed","track":"me","ms":3000,"detail":"disk-low"}"#)

        // the live stream: the mono is the AVERAGE of the channels, not one of them
        let opposite = track("opposite.m4a")
        try? opposite.open()
        feed(opposite, [[Float](repeating: 0.5, count: 48_000), [Float](repeating: -0.5, count: 48_000)], rate: 48_000, startMs: 0)
        opposite.barrier()
        c.check("stream: opposite channels average to silence", opposite.takeLevel() == 0)
        let same = track("same.m4a")
        try? same.open()
        feed(same, [[Float](repeating: 0.5, count: 48_000), [Float](repeating: 0.5, count: 48_000)], rate: 48_000, startMs: 0)
        same.barrier()
        c.check("stream: equal channels pass at full level", same.takeLevel() > 0.8)
        _ = close(opposite)
        _ = close(same)

        // the 16 kHz conversion: a tone in the band passes, a tone above Nyquist (which would alias) is gone
        func tone(_ hz: Double, rate: Double, seconds: Double) -> [Float] {
            (0..<Int(rate * seconds)).map { Float(0.5 * sin(2 * .pi * hz * Double($0) / rate)) }
        }
        func through(_ samples: [Float], rate: Double) -> [Float]? {
            guard let converter = Track.streamConverter(fromRate: rate),
                  let format = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: rate, channels: 1, interleaved: false) else { return nil }
            var out: [Float] = []
            var offset = 0
            let chunk = Int(rate / 10)
            while offset < samples.count {
                let end = min(offset + chunk, samples.count)
                guard let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(end - offset)),
                      let data = buffer.floatChannelData else { return nil }
                buffer.frameLength = AVAudioFrameCount(end - offset)
                for index in offset..<end { data[0][index - offset] = samples[index] }
                guard let converted = Track.resample(converter, buffer).0, let channel = converted.floatChannelData else { return nil }
                out.append(contentsOf: UnsafeBufferPointer(start: channel[0], count: Int(converted.frameLength)))
                offset = end
            }
            return out
        }
        let inBand = 0.5 / 2.0.squareRoot()
        c.check("converter: quality is the maximum", Track.streamConverter(fromRate: 48_000)?.sampleRateConverterQuality == AVAudioQuality.max.rawValue)
        for rate in [48_000.0, 44_100.0] {
            if let tone1k = through(tone(1_000, rate: rate, seconds: 2), rate: rate), tone1k.count > 16_000 {
                c.check("converter: 1 kHz from \(Int(rate)) Hz passes within 0.1 dB", abs(rms(tone1k[8_000...]) / inBand - 1) < 0.012)
                c.check("converter: about 2 s of 16 kHz comes out", tone1k.count > 31_000 && tone1k.count <= 32_100)
            } else {
                c.check("converter: 1 kHz from \(Int(rate)) Hz converts", false)
            }
            // 10 kHz and 12 kHz are above the 8 kHz Nyquist of the output: unfiltered they would fold to 6 kHz and 4 kHz
            for hz in [10_000.0, 12_000.0] {
                if let high = through(tone(hz, rate: rate, seconds: 2), rate: rate), high.count > 16_000 {
                    let leftover = rms(high[8_000...]) / inBand
                    c.check("converter: \(Int(hz)) Hz from \(Int(rate)) Hz does not alias (below -90 dB)", leftover < 0.000_031_6)
                } else {
                    c.check("converter: \(Int(hz)) Hz from \(Int(rate)) Hz converts", false)
                }
            }
        }

        // voice processing is off, by policy, and the microphone code reads and enforces it
        c.check("mic policy: the constant is off (Mic.swift enforces it at engine start; a real engine is only in acceptance)", MicPolicy.voiceProcessing == false)
        c.check("mic: an input node with voice processing on is changed", MicPolicy.needsChange(current: true))
        c.check("mic: an input node with it off is left alone", !MicPolicy.needsChange(current: false))

        // channels are kept, never one of them standing in for both
        let planarLeft: [Float] = [0.1, 0.2, 0.3]
        let planarRight: [Float] = [-0.1, -0.2, .nan]
        planarLeft.withUnsafeBufferPointer { l in
            planarRight.withUnsafeBufferPointer { r in
                let kept = Downmix.channels([(samples: l, channels: 1), (samples: r, channels: 1)])
                c.check("channels: planar stereo keeps both, a non-number is 0", kept?.channels == [[0.1, 0.2, 0.3], [-0.1, -0.2, 0]])
            }
        }
        let inter: [Float] = [0.1, -0.1, 0.2, -0.2]
        inter.withUnsafeBufferPointer { p in
            c.check("channels: interleaved stereo is split", Downmix.channels([(samples: p, channels: 2)])?.channels == [[0.1, 0.2], [-0.1, -0.2]])
        }
        let surround: [Float] = [1, 1, 1, 0, 0, 0]
        surround.withUnsafeBufferPointer { p in
            c.check("channels: more than two are averaged, not cut", Downmix.channels([(samples: p, channels: 3)])?.channels == [[1, 0]])
        }
        c.check("channels: the average of two", Downmix.average([[1, 0.5], [0, -0.5]]) == [0.5, 0])
        c.check("archive: the file rate follows the source", Archive.fileRate(forSource: 44_100) == 44_100
                && Archive.fileRate(forSource: 47_999.7) == 48_000 && Archive.fileRate(forSource: 96_000) == 96_000
                && Archive.fileRate(forSource: 1_000) == 48_000)
        c.check("archive: a headset's 16 and 24 kHz are written at 48 kHz", Archive.fileRate(forSource: 16_000) == 48_000
                && Archive.fileRate(forSource: 24_000) == 48_000 && Archive.fileRate(forSource: 32_000) == 48_000)
        checkArchiveMore(c, folder: folder, output: output)
    }

    private static func checkArchiveMore(_ c: Checker, folder: URL, output: Output) {
        func track(_ file: String, lateChannels: Int = 1, holdMs: Double = 0, bitDepths: [Int] = Archive.bitDepths) -> Track {
            Track(name: "me", fileName: file, directory: folder, startOffsetMs: 0, output: output,
                  lateChannels: lateChannels, holdMs: holdMs, bitDepths: bitDepths)
        }
        func close(_ track: Track) -> Bool {
            let end = track.settle().endMs
            return track.finish(padToMs: end)
        }

        // a rise in rate (headset at 24 kHz, then a 48 kHz device): the file is 48 kHz from the start, and
        // the 48 kHz audio after the switch goes in untouched
        let narrow = [stereoSignal(frames: 24_000, from: 1_000)[0]]
        let wide = [stereoSignal(frames: 48_000, from: 1_000)[0]]
        let rise = track("rise.m4a")
        try? rise.open()
        feed(rise, narrow, rate: 24_000, startMs: 0)
        feed(rise, wide, rate: 48_000, startMs: 1_000)
        _ = close(rise)
        if let back = read(folder.appendingPathComponent("rise.m4a")), back.channels.count == 1 {
            c.check("rate: a source that starts at 24 kHz is written at 48 kHz", isAppleLossless(back.format, rate: 48_000, channels: 1))
            let line = back.channels[0]
            var at = -1
            if line.count >= 96_000 {
                for start in 47_000...min(line.count - wide[0].count, 53_000) where line[start..<(start + 8)].elementsEqual(wide[0][0..<8]) {
                    at = start
                    break
                }
            }
            c.check("rate: after the rise the 48 kHz audio is exact, within 100 ms of its time",
                    at >= 47_000 && at <= 48_000 + 4_800 && Array(line[at..<(at + wide[0].count)]) == wide[0])
            c.check("rate: the narrow-band second was converted, not dropped", rms(line[2_000..<46_000]) > 0.1)
        } else {
            c.check("rate: the rise file reads back", false)
        }

        // the disk guard before any writer exists: nothing is opened later
        let early = track("early.m4a")
        try? early.open()
        early.stopForDisk()
        early.barrier()
        feed(early, [wide[0]], rate: 48_000, startMs: 0)
        early.barrier()
        c.check("disk: a side with no writer when the disk ran low never opens one", !FileManager.default.fileExists(atPath: folder.appendingPathComponent("early.m4a").path))
        c.check("disk: and does not report a finished file", !close(early))

        // a side that hears nothing: after 30 s it opens its file in the side's own shape (the tap's is stereo)
        let late = track("late.m4a", lateChannels: 2)
        try? late.open()
        late.keepUp(nowMs: 31_000)
        late.barrier()
        c.check("late: a silent far side's file is finished", late.finish(padToMs: 31_000))
        if let back = read(folder.appendingPathComponent("late.m4a")) {
            c.check("late: the silent far side's file is stereo 48 kHz, 31 s of silence",
                    isAppleLossless(back.format, rate: 48_000, channels: 2) && back.channels[0].count == 31 * 48_000
                        && back.channels.allSatisfy { $0.allSatisfy { $0 == 0 } })
        } else {
            c.check("late: the silent far side's file reads back", false)
        }

        // above full scale: saturates (never wraps), and is counted
        var loud = [Float](repeating: 0, count: 48_000)
        for index in 0..<loud.count { loud[index] = Float(1.5 * sin(Double(index) * 0.05)) }
        let hot = track("hot.m4a")
        try? hot.open()
        feed(hot, [loud], rate: 48_000, startMs: 0)
        let hotEnd = hot.settle().endMs
        let counted = hot.overRangeCount()
        _ = hot.finish(padToMs: hotEnd)
        let expectedOver = Int64(loud.filter { abs($0) > 1 }.count)
        c.check("clip: samples beyond full scale are counted", counted == expectedOver && counted > 0)
        if let back = read(folder.appendingPathComponent("hot.m4a")), back.channels.count == 1, back.channels[0].count == loud.count {
            var wrapped = 0
            for index in 0..<loud.count {
                let wanted = max(-1, min(1, loud[index]))
                if abs(back.channels[0][index] - wanted) > 2.0 / 8_388_608 { wrapped += 1 }
            }
            c.check("clip: beyond full scale it saturates, it does not wrap", wrapped == 0)
        } else {
            c.check("clip: the hot file reads back", false)
        }

        // the 16-bit setting works (the fallback when the encoder refuses 24); a first depth the encoder
        // cannot start falls through to the next
        let sixteen = track("sixteen.m4a", bitDepths: [16])
        try? sixteen.open()
        feed(sixteen, [wide[0]], rate: 48_000, startMs: 0)
        _ = close(sixteen)
        if let back = read(folder.appendingPathComponent("sixteen.m4a")) {
            let description = back.format.streamDescription.pointee
            c.check("archive: the 16-bit setting writes Apple Lossless at 16 bit", description.mFormatID == kAudioFormatAppleLossless
                    && description.mFormatFlags == 1 && back.channels.count == 1 && back.channels[0].count == wide[0].count)
        } else {
            c.check("archive: the 16-bit file reads back", false)
        }

        // a first buffer that arrives late: the time before it is silence, the audio is exact
        let tardy = track("tardy.m4a")
        try? tardy.open()
        feed(tardy, [wide[0]], rate: 48_000, startMs: 500)
        _ = close(tardy)
        if let back = read(folder.appendingPathComponent("tardy.m4a")), back.channels.count == 1 {
            let line = back.channels[0]
            c.check("late buffer: 500 ms of silence, then the audio exactly",
                    line.count == 24_000 + wide[0].count && line[0..<24_000].allSatisfy { $0 == 0 } && Array(line[24_000...]) == wide[0])
        } else {
            c.check("late buffer: the file reads back", false)
        }

        // two sides of different lengths end the same length
        let one = track("one.m4a")
        let two = track("two.m4a")
        try? one.open()
        try? two.open()
        feed(one, [wide[0]], rate: 48_000, startMs: 0)
        feed(two, [wide[0] + wide[0]], rate: 48_000, startMs: 0)
        let end = max(one.settle().endMs, two.settle().endMs)
        let finishedOne = one.finish(padToMs: end)
        let finishedTwo = two.finish(padToMs: end)
        let first = read(folder.appendingPathComponent("one.m4a"))
        let second = read(folder.appendingPathComponent("two.m4a"))
        c.check("sides: both files end at the same length", finishedOne && finishedTwo
                && first?.channels.first?.count == 96_000 && second?.channels.first?.count == 96_000)

        // a many-input interface: input 1 unless it is silent and input 2 is not
        func decide(_ one: Float, _ two: Float, ms: Double) -> Int? {
            var picker = MicChannelPicker()
            picker.observe(first: one, second: two)
            return picker.decision(elapsedMs: ms)
        }
        c.check("mic input: a live input 1 is chosen at once", decide(0.2, 0, ms: 100) == 0)
        c.check("mic input: nothing yet, so wait", decide(0, 0, ms: 500) == nil)
        c.check("mic input: input 1 silent and input 2 live, after 2 s, is input 2", decide(0, 0.1, ms: 2_000) == 1)
        c.check("mic input: both silent after 2 s is input 1", decide(0, 0, ms: 2_000) == 0)
        c.check("mic input: a faint input 1 stays input 1", decide(0.0005, 0.3, ms: 2_000) == 0)
        let chooser = MicChannelChooser()
        let quiet = [Float](repeating: 0, count: 4_800)
        let voice = [Float](repeating: 0.2, count: 4_800)
        var delivered: [MicChannelChooser.Delivery] = []
        for step in 0..<21 { delivered += chooser.feed(first: quiet, second: voice, rate: 48_000, heardMs: Double(step) * 100) }
        c.check("mic input: held buffers are all delivered, in order, from input 2", chooser.chosen == 1 && delivered.count == 21
                && delivered.allSatisfy { $0.samples == voice } && delivered.map { $0.heardMs } == (0..<21).map { Double($0) * 100 })
        let direct = MicChannelChooser()
        c.check("mic input: a live input 1 delivers its first buffer without waiting",
                direct.feed(first: voice, second: quiet, rate: 48_000, heardMs: 0).count == 1 && direct.chosen == 0)

        // the decision survives a tap reinstall on the same device, and a new device decides afresh
        var keeper = MicChannelKeeper()
        let onA = keeper.chooser(forDevice: "A")
        for step in 0..<21 { _ = onA.feed(first: quiet, second: voice, rate: 48_000, heardMs: Double(step) * 100) }
        let again = keeper.chooser(forDevice: "A")
        c.check("mic input: a reinstall on the same device keeps the choice (input 2)", again === onA && again.chosen == 1)
        let onB = keeper.chooser(forDevice: "B")
        c.check("mic input: a different device decides afresh", onB !== onA && onB.chosen == nil)

        // a held run, after keepUp has padded a late mic's side: it lands at its own time, not at the padded floor
        let held = track("held.m4a", holdMs: MicChannelPicker.patienceMs)
        try? held.open()
        held.keepUp(nowMs: 31_000)
        held.barrier()
        feed(held, [wide[0]], rate: 48_000, startMs: 28_000)
        let heldEnd = held.settle().endMs
        c.check("hold: a held run finishes", held.finish(padToMs: heldEnd))
        if let back = read(folder.appendingPathComponent("held.m4a")), back.channels.count == 1 {
            let line = back.channels[0]
            let at = 28 * 48_000
            c.check("hold: the held audio sits exactly at its timestamp", line.count == at + wide[0].count
                    && line[0..<at].allSatisfy { $0 == 0 } && Array(line[at...]) == wide[0])
        } else {
            c.check("hold: the held file reads back", false)
        }

        // the protocol: the over-range counts are an addition, absent when not given
        c.check("json: stopped with over-range counts", Message.stopped(durationMs: 5, files: [], capturedMe: true, capturedThem: true,
                                                                       overRange: (me: 0, them: 12))
            == #"{"t":"stopped","durationMs":5,"files":{},"captured":{"me":true,"them":true},"overRange":{"me":0,"them":12}}"#)
    }
}
