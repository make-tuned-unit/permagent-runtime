// permagent-audiocap — the meeting recorder's native helper (protocol v2, Node 0b of
// docs/orchestrator/MEETINGS_AGENT_DAG_2026-11-18.md).
//
// WHAT IT DOES. Records both sides of a call in one process, on one clock:
//   me    the microphone (AVAudioEngine, first channel, voice processing off)   Mic.swift
//   them  the computer's sound, through a Core Audio process tap (macOS 14.4+)  SystemTap.swift
// Permagent never joins the call. Each side becomes a retained AAC file and a live stream
// of 16 kHz pcm frames for transcription (Track.swift). The ScreenCaptureKit path of v1,
// its Screen Recording prompt and its WAV chunks are gone.
//
// WHY A SEPARATE BINARY. Core Audio taps and AVAudioEngine are block- and delegate-based
// Apple APIs that are a few lines of Swift and a great deal of unverifiable objc2 in Rust.
// A helper process also fails safely: if capture dies, the shell restarts it as the next
// part of the same meeting instead of going down with it.
//
// WHAT "THEM" LEAVES OUT. Permagent's own sound: this helper, the app that started it
// (`--parent-pid`), every process descended from the app, and every process Core Audio
// reports under `--exclude-bundle-id`. NOT YET VERIFIED: sound the app plays through its
// WKWebView. WebKit renders audio in XPC helpers that are children of launchd, not of the
// app; they are only left out if Core Audio attributes them to the app's bundle id. This
// has to be checked in a live run (play text-to-speech in Permagent while recording: the
// `them` level must stay at 0). There is no public API for "which app is this XPC helper
// working for", and no private one is used here.
//
// With `--include-bundle-id` only that one application is recorded: its own process and
// the helper processes verified as belonging to it (see Core.swift). If none can be
// verified, no system audio is recorded at all, rather than everything.
//
// ARGUMENTS (unknown flags, missing values and repeated flags are errors, exit 1)
//   --out <dir>                 where the files go; created if missing            (required)
//   --parent-pid <pid>          the shell; when it is gone, stop and finish       (default: the real parent)
//   --sides mic|system|both     which sides to record                             (default: both)
//   --mic-device <uid|auto>     Core Audio device UID of the microphone           (default: auto)
//   --exclude-bundle-id <id>    Permagent's own bundle id
//   --include-bundle-id <id>    record only this application's sound
//   --part <n> --start-ms <ms>  ADDITION to Node 0b. A restart after a crash: this run is
//                               part n (n >= 1) of the meeting and begins at meeting time ms.
//                               It writes me.<n>.m4a / them.<n>.m4a and never touches earlier files.
//   --self-test                 exercise the pure logic; exit 0 or 1; touches no audio and no permission
//   --version                   print the protocol version as JSON; exit 0
//   --list-source-scope         with --include-bundle-id: print which processes would be
//                               recorded (SCOPE lines on stderr); no tap is created
// The v1 flags --chunk-seconds, --pcm-diagnostics, --preflight-only and
// --require-existing-permission are refused by name.
//
// STDOUT: one JSON object per line.
//   {"t":"ready","sampleRate":16000,"tracks":["me","them"]}
//       Meeting time starts at this line. `tracks` are the sides being recorded.
//   {"t":"part","n":<n>,"ms":<meeting ms>}
//       Right after `ready`, only when started with --part n >= 1.
//   {"t":"pcm","track":"me"|"them","ms":<meeting ms>,"n":1600,"b64":"<base64>"}
//       100 ms of 16 kHz mono float32, little-endian. `n` is always 1600. `ms` is the meeting
//       time of the first sample. The last frame before a pause, a gap or the end is filled
//       up with zeros. Silence that only pads the file is not sent: `ms` simply jumps.
//   {"t":"level","me":0..1,"them":0..1}
//       Ten a second. RMS of the last 100 ms, -60 dB..0 dB mapped onto 0..1. 0 while paused.
//   {"t":"warn","code":<code>[,"track":"me"|"them"][,"ms":<meeting ms>][,"detail":<word>]}
//       `track`, `ms` and `detail` are ADDITIONS to Node 0b, present only when they apply.
//       no-mic           the microphone is not recording. detail: permission | no-input-device |
//                        device-refused | no-input-format | start-failed. Except for
//                        permission it is retried (1, 2, 4 s, then every 5 s).
//       mic-gone         the chosen microphone is not there; recording from Auto. After this
//                        code the selection IS auto.
//       no-system-audio  no system audio. detail: tap-create-<status> | tap-format-unreadable |
//                        tap-format-unsupported | no-output-device | aggregate-create-<status> |
//                        ioproc-<status> | device-start-<status> | scope-unresolved | silent.
//                        All but `silent` mean the tap is not running; it is retried (2, 5 s,
//                        then every 15 s, and on device changes). `silent` is a hint: the tap
//                        runs but has only ever delivered exact zeros while another app has
//                        been playing for 10 s, which is what a refused "System Audio
//                        Recording" permission looks like. There is no "cleared" code: treat
//                        `level.them > 0` as the all-clear.
//       rate-changed     a side's sample rate changed (with `track`). Nothing to do: the
//                        stream stays 16 kHz.
//       gap              time is missing from a side (with `track`; `ms` is the meeting time
//                        where the missing span begins; it is silence in the file), or, with
//                        detail stream-overflow, stdout was read too slowly and the oldest
//                        pcm frames were dropped (the files are unaffected).
//   {"t":"stopped","durationMs":<meeting ms>,"files":{"me":"me.m4a","them":"them.m4a"}}
//       Last line. `durationMs` is the meeting time at the end (it includes --start-ms).
//       `files` lists only the files that finished cleanly, by name inside --out.
//
// STDIN: one command per line.
//   pause | resume | mic <uid|auto> | stop
// While paused the meeting clock runs on and nothing is recorded: the pause is silence in
// both files. End of input is not a stop (ADDITION to Node 0b, see Recorder.startCommandReader).
// SIGTERM and SIGINT stop cleanly, as does the parent going away or stdout being closed.
//
// FILES in --out: me.m4a and them.m4a (part n: me.<n>.m4a, them.<n>.m4a). AAC mono, HE-AAC
// 16 kb/s at 48 kHz when the Mac's encoder takes it, else the next entry of
// EncoderCandidate.ladder (the choice is logged). 5 s movie fragments: a kill loses at most
// the last ~5 s. File time is part time: file time + --start-ms = meeting time, on both
// files, and both are padded to the same end on a clean stop. An existing file is never
// overwritten (exit 1, `ERROR exists`).
//
// STDERR: diagnostics. Counts, levels, rates, status codes and device names only; never audio.
//   READY ...           once, when `ready` is sent
//   ERROR <kind> <...>  fatal; the process exits non-zero right after
//   WARN / INFO / STAT / SCOPE / SOURCE ...   everything else
//
// EXIT CODES
//   0  stopped cleanly (stop command, signal, parent gone, stdout closed) and every file
//      finished; also --self-test passed, --version, --list-source-scope found processes
//   1  failure: bad arguments (ERROR arguments), output folder or file unusable (ERROR write),
//      output file already there (ERROR exists), --list-source-scope found nothing
//      (ERROR source), --self-test failed
//   2  permission, as in v1: nothing could be recorded because access is denied. Only
//      possible with --sides mic (microphone denied); with any other --sides the recording
//      carries on with what is available and says so with `warn`.
//   3  unsupported OS: a system side was asked for below macOS 14.4 (ERROR unsupported-os)
//   4  the recording stopped but at least one file did not finish cleanly (ERROR write);
//      its fragments up to the last few seconds are on disk
//
// PERMISSIONS, public API only. Microphone: AVCaptureDevice. System audio: creating the tap
// is what makes macOS ask; there is no public call to ask in advance or to read the answer
// (the TCC framework is private and is not used), hence the `silent` hint above.
//
// Parts of the approach follow the yogurt recorder (MIT, © 2026 Frigade); the files that
// do say so at the top, and the notice is in THIRD_PARTY_NOTICES.md.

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
