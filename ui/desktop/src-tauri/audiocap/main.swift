// permagent-audiocap — the meeting recorder's native helper (protocol v2, Node 0b of
// docs/orchestrator/MEETINGS_AGENT_DAG_2026-11-18.md).
//
// WHAT IT DOES. Records both sides of a call in one process, on one clock:
//   me    the microphone (AVAudioEngine, first channel, voice processing OFF)   Mic.swift
//   them  the computer's sound, through a Core Audio process tap (macOS 14.4+)  SystemTap.swift
// Permagent never joins the call. Each side becomes a retained LOSSLESS file (Apple Lossless)
// and a live stream of 16 kHz pcm frames for transcription (Track.swift). The ScreenCaptureKit
// path of v1, its Screen Recording prompt and its WAV chunks are gone.
//
// Built for macOS 13.0. The microphone side works from 13.0; the system side needs 14.4
// and is behind availability checks, so on 13.0 to 14.3 only `--sides mic` records.
//
// WHY A SEPARATE BINARY. Core Audio taps and AVAudioEngine are block- and delegate-based
// Apple APIs that are a few lines of Swift and a great deal of unverifiable objc2 in Rust.
// A helper process also fails safely: if capture dies, the shell restarts it as the next
// part of the same meeting instead of going down with it.
//
// WHAT "THEM" LEAVES OUT. Permagent's own sound: this helper, the app that started it
// (`--parent-pid`), every process descended from the app, and every process Core Audio
// reports under `--exclude-bundle-id`.
//
// NOTE FOR THE SHELL: THE APP'S OWN WEBVIEW SOUND IS NOT LEFT OUT. WebKit renders a
// WKWebView's audio in XPC helpers that are children of launchd and carry WebKit's bundle
// id, not the app's. There is no public API for "which app is this helper working for",
// no private one is used here, and leaving WebKit's helper out by name would also drop
// Safari calls and calls taken in Permagent's in-app browser. So, while a recording runs:
//   - the app must not play sound through the webview (speech, chimes): play it from the
//     native process, which IS left out by pid, or not at all;
//   - the shell should hide "them" segments that overlap anything the app did play.
// Acceptance check: play text-to-speech in Permagent while recording and watch `level.them`.
//
// With `--include-bundle-id` only that one application is recorded: its own process and
// the helper processes verified as belonging to it (see Core.swift). If none can be
// verified, no system audio is recorded at all, rather than everything. For the same
// WebKit reason, scoping to Safari (and probably FaceTime) is expected to record nothing.
//
// ARGUMENTS (unknown flags, missing values and repeated flags are errors, exit 1)
//   --out <dir>                 where the files go; created if missing            (required)
//   --parent-pid <pid>          the shell; when it is gone, stop and finish       (default: the real parent)
//   --sides mic|system|both     which sides to record                             (default: both)
//   --mic-device <uid|auto>     Core Audio device UID of the microphone           (default: auto)
//   --exclude-bundle-id <id>    Permagent's own bundle id
//   --include-bundle-id <id>    record only this application's sound
//   --part <n> --start-ms <ms>  ADDITION to Node 0b. n is 0..9999. Part 0 is the first run (the
//                               default; it takes no --start-ms other than 0). A restart after a
//                               crash is part n >= 1, must give --start-ms, begins at that meeting
//                               time, writes me.<n>.m4a / them.<n>.m4a and never touches earlier files.
//   --self-test                 exercise the logic, and the lossless archive by writing and reading real files in a
//                               temporary folder (removed afterwards); exit 0 or 1; touches no audio device and no permission
//   --version                   print the protocol version as JSON; exit 0
//   --list-source-scope         with --include-bundle-id: print which processes would be
//                               recorded (SCOPE lines on stderr); no tap is created
//   --probe-system-audio        try to find out whether System Audio Recording is allowed
//                               (Probe.swift; MEANING UNVERIFIED until a real run). Prints one line,
//                               {"t":"probe","systemAudio":"granted"|"silent"|"error","detail":<word>},
//                               and exits 0 (granted or silent), 1 (error) or 3 (below macOS 14.4:
//                               the line then says error / unsupported-os, and there is no ERROR line).
//                               It may itself raise the system's permission prompt: run it only on an
//                               explicit action by the person, never at launch. A recording never runs it.
// The v1 flags --chunk-seconds, --pcm-diagnostics, --preflight-only and
// --require-existing-permission are refused by name.
//
// MEETING TIME is awake time. It is counted on the host clock (mach absolute time), which
// stops while the Mac sleeps: file time and `ms` always agree with each other, and both
// fall behind the wall clock by any sleep. A sleep is reported (`warn gap`, detail `sleep`).
// Each side follows its own device's sample clock inside a run; a device that runs slow is
// corrected with silence, one that runs fast is not cut, so the two sides can differ by a
// fraction of a second over hours. Anything that lines the sides up must search for the lag.
//
// STDOUT: one JSON object per line.
//   {"t":"ready","sampleRate":16000,"tracks":["me","them"],"hostTimeNs":<n>,"wallClockMs":<n>}
//       Meeting time starts at this line. `tracks` are the sides asked for (what was really
//       heard is in `stopped.captured`). ADDITIONS to Node 0b: `hostTimeNs` is the host
//       clock (mach absolute time in ns) and `wallClockMs` the wall clock (ms since 1970) at
//       meeting-time zero of this run, so the shell can place a restarted part exactly: a
//       part's clock starts at its own `ready`, a little after the shell chose --start-ms.
//   {"t":"part","n":<n>,"ms":<meeting ms>}
//       Right after `ready`, only when started with --part n >= 1.
//   {"t":"pcm","track":"me"|"them","ms":<meeting ms>,"n":1600,"b64":"<base64>"}
//       100 ms of 16 kHz mono float32, little-endian. `n` is always 1600. `ms` is the meeting
//       time of the first sample. The last frame before a pause, a gap or the end is filled
//       up with zeros. Silence that only pads the file is not sent: `ms` simply jumps.
//   {"t":"level","me":0..1,"them":0..1}
//       Ten a second. RMS of the last 100 ms, -60 dB..0 dB mapped onto 0..1. A tick that
//       falls between two buffers repeats the last value once. 0 while paused.
//   {"t":"warn","code":<code>[,"track":"me"|"them"][,"ms":<meeting ms>][,"detail":<word>][,"durationMs":<ms>]}
//       `track`, `ms`, `detail` and `durationMs` are ADDITIONS to Node 0b, present only when they apply.
//       no-mic           the microphone is not recording. detail: permission | no-input-device |
//                        device-refused | no-input-format | start-failed. Except for
//                        permission it is retried (1, 2, 4 s, then every 5 s).
//       mic-gone         the chosen microphone is not there; recording from Auto. After this
//                        code the selection IS auto.
//       no-system-audio  detail says which of three kinds this is.
//                        A technical failure: tap-create-<status> | tap-format-unsupported |
//                          no-output-device | aggregate-create-<status> | ioproc-<status> |
//                          device-start-<status> | scope-unresolved. Retried (2, 5 s, then every
//                          15 s, and on device changes). <status> is a signed number: match by prefix.
//                          no-usable-cycles: the tap starts, but two rebuilt taps in a row have
//                          delivered no cycle that could be read; it goes on being rebuilt every 30 s.
//                          aggregate-output: the default output is a Multi-Output or other
//                          aggregate device with no real device in it to take a clock from.
//                          tap-layout-unknown: the output device's own inputs could not be read,
//                          so the tap's place among the buffers cannot be known. These two are
//                          not retried on a timer, only when the default output changes.
//                        running: a tap reported with any of the details above is delivering
//                          cycles again (sound or not). The shell can drop the technical error.
//                        A HINT, not a verdict: silent-so-far. The tap runs, was rebuilt once,
//                          and has still only delivered exact zeros while another app has been
//                          playing. A refused permission looks like this; so does a call in
//                          which nobody has spoken yet. THE SHELL MUST SHOW IT AS A HINT THAT
//                          CLEARS ITSELF ("nothing heard from the other side yet; if this
//                          stays, check System Audio Recording in System Settings"), never as
//                          "permission denied". The tap is rebuilt every 30 s while this lasts.
//                          (A detail `permission` is reserved for a verified probe; this
//                          version never sends it.)
//                        cleared: the first non-zero sample arrived after silent-so-far. One
//                          line per hint. This, not `level.them` (whose floor is -60 dB), is
//                          the all-clear for the hint.
//       rate-changed     a side's sample rate changed (with `track`). Nothing to do: the
//                        stream stays 16 kHz.
//       gap              time is missing from a side (with `track`; `ms` is the meeting time
//                        where the missing span begins; it is silence in the file);
//                        or detail stream-overflow: stdout was read too slowly and the oldest
//                        pcm frames were dropped (the files are unaffected);
//                        or detail sleep: the Mac slept for `durationMs`; `ms` is the meeting
//                        time at which it did (meeting time did not advance).
//       file-failed      NEW CODE. A side's file stopped being written (disk, encoder), with
//                        `track` and the `ms` up to which it held audio. With detail `disk-low`
//                        (ADDITION) the helper stopped on purpose, before the disk was full
//                        (under 128 MiB free on the --out volume, checked every 5 s): the file was
//                        finished cleanly and plays to `ms`, and the shell's own, larger floor
//                        (512 MiB to start a part) makes it say `audio-not-saved`. Both sides send
//                        it. The file is still not in `stopped.files`, and the exit is 4. The pcm stream carries
//                        on; restart the helper as a new part to keep retaining audio. What was
//                        written stays on disk as fragments, with one exception: a file that
//                        failed in its first ten seconds and for which no other encoder would
//                        start has been removed (it is not in `stopped.files` either way). The
//                        run will end with exit 4.
//   {"t":"stopped","durationMs":<meeting ms>,"files":{"me":"me.m4a","them":"them.m4a"},"captured":{"me":true,"them":false}}
//       Last line. `durationMs` is the meeting time at the end (it includes --start-ms).
//       `files` lists only the files that finished cleanly, by name inside --out.
//       ADDITION: `captured` says whether any non-silent audio was recorded on each side
//       (false for a side that was not asked for). ADDITION: `overRange` {"me":n,"them":n} counts
//       samples beyond full scale per side (they clip in the 24-bit archive; the tap sums every
//       process in float, so it can happen).
//
// STDIN: one command per line.
//   pause | resume | mic <uid|auto> | stop
// While paused the meeting clock runs on and nothing is recorded: the pause is silence in
// both files. End of input is not a stop (ADDITION to Node 0b, see Recorder.startCommandReader).
// SIGTERM, SIGINT and SIGHUP stop cleanly, as does the parent going away or stdout being closed.
//
// FILES in --out: me.m4a and them.m4a (part n: me.<n>.m4a, them.<n>.m4a). APPLE LOSSLESS (ALAC)
// in an m4a container, 24 bit, written as the source delivers it: the microphone's own rate and
// its first input (mono; on an interface with several inputs, input 2 if input 1 is silent and
// input 2 is not during the first 2 s, logged), the far side's tap at its own rate and channel
// count (stereo, as the tap reports). A source under 44.1 kHz (a headset in hands-free mode) is
// written at 48 kHz, so a later move to a 48 kHz device is not squeezed down. Nothing is resampled or mixed down for the archive
// while the source's format holds; a source that changes rate or channels mid-part is converted
// into the file's format (maximum-quality converter) and reported with `rate-changed`. The file's
// format is fixed by the first audio to arrive; a side that hears nothing for 30 s gets a 48 kHz
// file of silence (stereo for the far side, mono for the microphone). A side with no file yet when
// the disk runs low never opens one (file-failed, disk-low). 5 s movie fragments: a kill loses at most the last ~5 s (about 7 s
// of silence on a side with nothing arriving); a file that was never finished plays. There is no
// lossy fallback: if the Apple Lossless encoder will not start at 24 bit it is tried at 16 bit,
// and if it will not start at all the side reports `file-failed` while its stream carries on.
// Float samples are written with no gain, limiting or dither; values beyond full scale clip when
// they become 24-bit integers (a float tap or microphone should not exceed it).
// SIZE (measured with synthetic voice-like signals, 48 kHz, 24 bit; real speech differs a little):
//   mono (me)                 310 to 360 MB per hour   (ratio 0.60 to 0.70 of 518 MB raw)
//   stereo (them)             520 to 650 MB per hour   (ratio 0.50 to 0.63 of 1,036 MB raw)
//   both sides                about 0.85 to 1.0 GB per hour; the worst case, noise that does not
//                             compress at all, is 1.55 GB per hour (26 MB per minute)
// The shell asks for 512 MiB free before it starts a part (about 20 minutes of the worst case);
// this helper finishes its files at under 128 MiB free (DiskGuard, Core.swift).
// File time is part time: file time + --start-ms = meeting time, on both files, and both are
// padded to the same end on a clean stop. An existing file is never overwritten (exit 1,
// `ERROR exists`). Gaps (pauses, device switches, delivery losses, sleep) are written as silence.
// THE LIVE STREAM is the same audio, not the file's: the channels averaged to mono, converted
// to 16 kHz (Whisper's input) as float32 by AVAudioConverter at maximum quality; never int16.
// MICROPHONE: voice processing (echo cancellation, noise suppression, automatic gain) is off and
// is checked on every start (INFO "microphone voice processing: off"); the engine's input runs at
// the hardware's own rate in float32.
// Also in --out while a helper runs: `.permagent-audiocap.part<n>.lock` (PartLock.swift),
// so two helpers can never write the same part. It holds the helper's pid, is removed on
// exit, and may be left behind by a kill; a leftover is taken over only when the process
// it names is gone. A live one means exit 1, `ERROR exists`.
//
// STDERR: diagnostics. Counts, levels, rates, status codes and device names only; never
// audio. Written through a bounded queue: if nobody reads stderr the oldest lines are
// dropped (and counted), and the recording is not affected.
//   READY ...           once, when `ready` is sent
//   ERROR <kind> <...>  fatal; the process exits non-zero right after. Kinds: arguments,
//                       write, exists, permission, unsupported-os, source
//   SCOPE ... / SCOPE_ONLY ...   --list-source-scope: one SCOPE line per audio process, then
//                       one SCOPE_ONLY line with how many were selected
//   WARN / INFO / STAT / SOURCE ...   everything else
//
// EXIT CODES
//   0  stopped cleanly (stop command, signal, parent gone, stdout closed) and every file
//      finished; also --self-test passed, --version, --list-source-scope found processes,
//      --probe-system-audio gave an answer
//   1  failure: bad arguments (ERROR arguments), output folder, file or part lock unusable
//      (ERROR write), output file already there or another helper on the same part
//      (ERROR exists), --list-source-scope found nothing (ERROR source), --self-test failed,
//      --probe-system-audio could not test (no ERROR line: the probe line says why)
//   2  permission, as in v1: nothing could be recorded because access is denied. Only
//      possible with --sides mic (microphone denied; no file is left behind); with any other
//      --sides the recording carries on with what is available and says so with `warn`.
//   3  unsupported OS, below macOS 14.4: a system side (--sides system or both) or
//      --list-source-scope (ERROR unsupported-os), or the probe (no ERROR line: its one
//      line says error / unsupported-os)
//   4  the recording stopped but at least one file did not finish cleanly (ERROR write);
//      its fragments up to the last few seconds are on disk
//
// PERMISSIONS, public API only. Microphone: AVCaptureDevice. System audio: creating the tap
// is what makes macOS ask; there is no public call to ask in advance or to read the answer
// (the TCC framework is private and is not used), hence the hint above and the probe flag. The
// app's Info.plist needs NSAudioCaptureUsageDescription for the prompt to appear at all.
//
// This helper follows the approach of the yogurt recorder (MIT, © 2026 Frigade) and ports
// several passages of it; the notice is in THIRD_PARTY_NOTICES.md and must ship with the app.

import Darwin
import Foundation

signal(SIGPIPE, SIG_IGN)

func parseArguments() -> Args {
    switch Args.parse(Array(CommandLine.arguments.dropFirst())) {
    case .success(let parsed):
        return parsed
    case .failure(let problem):
        die("arguments", problem.message, .failure)
    }
}

let arguments = parseArguments()

switch arguments.mode {
case .selfTest:
    // before anything touches an audio device or a permission
    exit(SelfTest.run())
case .version:
    print(#"{"helper":"permagent-audiocap","protocol":\#(Wire.protocolVersion),"markers":["\#(Wire.protocolMarker)","\#(Wire.scopedSourceMarker)"]}"#)
    exit(ExitCode.ok.rawValue)
case .listSourceScope:
    exit(Recorder.listSourceScope(arguments))
case .probeSystemAudio:
    exit(Recorder.probeSystemAudio())
case .record:
    break
}

if arguments.sides.hasSystem {
    guard #available(macOS 14.4, *) else {
        die("unsupported-os", "system audio capture needs macOS 14.4 or newer; use --sides mic", .unsupportedOS)
    }
}

let recorder = Recorder(args: arguments)
recorder.run()
dispatchMain()
