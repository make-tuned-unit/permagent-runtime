//! Helper protocol v2, the reading side: what `permagent-audiocap` prints on stdout and
//! stderr, and what the shell tells the webview about its warnings.
//!
//! Pure: no process, no file, no Tauri. The authoritative description of the protocol is
//! the header of `audiocap/main.swift`; this module follows it and is deliberately
//! tolerant, because the helper and the shell are built separately:
//!   - a line whose `t` is not known is skipped (`ParsedLine::Unknown`);
//!   - fields that are not known are ignored;
//!   - a line that is not a JSON object, or lacks a field its `t` needs, is counted and
//!     skipped (`ParsedLine::Malformed`), never an error for the recording;
//!   - a `warn` code that is not known produces nothing; a `no-system-audio` detail that is
//!     not known produces nothing either, because that detail decides whether the line is
//!     a technical failure, a hint or an all-clear.
//!
//! Warning codes sent to the webview in `meeting_warning` (stable):
//!   far-side-quiet     soft hint: nothing has been heard from the other side yet. From the
//!                      helper's `no-system-audio` with detail `silent-so-far` (or the
//!                      reserved `permission`). Never "permission denied". `cleared: true`
//!                      follows when sound arrives.
//!   no-system-audio    the computer's sound is not being captured, with `detail` one of
//!                      tap-create | tap-format-unsupported | no-output-device |
//!                      aggregate-create | ioproc | device-start | scope-unresolved |
//!                      no-usable-cycles | aggregate-output | tap-layout-unknown (the
//!                      helper's status numbers are cut off). `cleared: true` follows when
//!                      the helper says `running`.
//!   no-mic             the microphone is not recording, with `detail` permission |
//!                      no-input-device | device-refused | no-input-format | start-failed
//!                      when the helper gave a known one. `cleared: true` follows when
//!                      microphone audio arrives again.
//!   mic-gone           the chosen microphone went away; the helper records from Auto.
//!   gap                audio is missing from a side (`track`), or `detail`
//!                      stream-overflow | sleep (with `durationMs`).
//!   file-failed        a side's file stopped being written (`track`); the shell starts a
//!                      new part.
//! `rate-changed` is recorded in the manifest and not sent: there is nothing to do or show.

use base64::Engine as _;
use serde_json::Value;

/// Samples in one `pcm` frame: 100 ms at 16 kHz.
pub const FRAME_SAMPLES: usize = 1_600;
/// The only sample rate the shell accepts in `ready`.
pub const SAMPLE_RATE: u32 = 16_000;
/// Samples below this magnitude are "exact zeros" for the far-side check (-120 dBFS).
const NON_ZERO_SAMPLE: f32 = 1.0e-6;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Track {
    Me,
    Them,
}

impl Track {
    pub const ALL: [Track; 2] = [Track::Me, Track::Them];

    pub fn as_str(self) -> &'static str {
        match self {
            Track::Me => "me",
            Track::Them => "them",
        }
    }

    pub fn parse(value: &str) -> Option<Track> {
        match value {
            "me" => Some(Track::Me),
            "them" => Some(Track::Them),
            _ => None,
        }
    }

    pub fn index(self) -> usize {
        match self {
            Track::Me => 0,
            Track::Them => 1,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct HelperWarn {
    pub code: String,
    pub track: Option<Track>,
    pub ms: Option<u64>,
    pub detail: Option<String>,
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HelperStopped {
    pub duration_ms: u64,
    /// Finished files by track, names inside the meeting folder. Names that are not one
    /// of the helper's own (`me.m4a`, `them.3.m4a`) are left out.
    pub files: Vec<(Track, String)>,
    pub captured_me: bool,
    pub captured_them: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum HelperMessage {
    Ready {
        tracks: Vec<Track>,
        host_time_ns: Option<u64>,
        wall_clock_ms: Option<i64>,
    },
    Part {
        n: u32,
        ms: u64,
    },
    Pcm {
        track: Track,
        ms: u64,
        samples: Vec<f32>,
    },
    Level {
        me: f32,
        them: f32,
    },
    Warn(HelperWarn),
    Stopped(HelperStopped),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParsedLine {
    Message(HelperMessage),
    /// Valid JSON with a `t` this shell does not know. Skipped, not counted as damage.
    Unknown,
    /// Not usable. Counted (the count goes to the manifest) and skipped.
    Malformed,
    /// Nothing but white space.
    Empty,
}

fn field_u64(object: &serde_json::Map<String, Value>, name: &str) -> Option<u64> {
    object.get(name).and_then(Value::as_u64)
}

fn field_str<'a>(object: &'a serde_json::Map<String, Value>, name: &str) -> Option<&'a str> {
    object.get(name).and_then(Value::as_str)
}

fn field_unit(object: &serde_json::Map<String, Value>, name: &str) -> Option<f32> {
    let value = object.get(name).and_then(Value::as_f64)?;
    if !value.is_finite() {
        return None;
    }
    Some(value.clamp(0.0, 1.0) as f32)
}

/// `me.m4a`, `them.m4a`, `me.<n>.m4a`, `them.<n>.m4a` with n in 1..=9999 and no leading
/// zero. Returns the track and the part (0 for the first file).
pub fn parse_audio_file_name(name: &str) -> Option<(Track, u32)> {
    let stem = name.strip_suffix(".m4a")?;
    let (track, part) = match stem.split_once('.') {
        None => (stem, None),
        Some((track, part)) => (track, Some(part)),
    };
    let track = Track::parse(track)?;
    let part = match part {
        None => 0,
        Some(digits) => {
            if digits.is_empty()
                || digits.len() > 4
                || digits.starts_with('0')
                || !digits.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            digits.parse::<u32>().ok()?
        }
    };
    Some((track, part))
}

fn decode_pcm(b64: &str) -> Option<Vec<f32>> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    if bytes.len() != FRAME_SAMPLES * 4 {
        return None;
    }
    let mut samples = Vec::with_capacity(FRAME_SAMPLES);
    for word in bytes.chunks_exact(4) {
        let sample = f32::from_le_bytes([word[0], word[1], word[2], word[3]]);
        // A sample that is not a number would poison every level computed from it.
        samples.push(if sample.is_finite() { sample } else { 0.0 });
    }
    Some(samples)
}

/// One line of the helper's stdout.
pub fn parse_line(line: &str) -> ParsedLine {
    let line = line.trim();
    if line.is_empty() {
        return ParsedLine::Empty;
    }
    let Ok(Value::Object(object)) = serde_json::from_str::<Value>(line) else {
        return ParsedLine::Malformed;
    };
    let Some(kind) = field_str(&object, "t") else {
        return ParsedLine::Malformed;
    };
    let message = match kind {
        "ready" => {
            if field_u64(&object, "sampleRate") != Some(u64::from(SAMPLE_RATE)) {
                return ParsedLine::Malformed;
            }
            let tracks = object
                .get("tracks")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(Value::as_str)
                        .filter_map(Track::parse)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            HelperMessage::Ready {
                tracks,
                host_time_ns: field_u64(&object, "hostTimeNs"),
                wall_clock_ms: object.get("wallClockMs").and_then(Value::as_i64),
            }
        }
        "part" => {
            let (Some(n), Some(ms)) = (field_u64(&object, "n"), field_u64(&object, "ms")) else {
                return ParsedLine::Malformed;
            };
            let Ok(n) = u32::try_from(n) else {
                return ParsedLine::Malformed;
            };
            HelperMessage::Part { n, ms }
        }
        "pcm" => {
            let track = field_str(&object, "track").and_then(Track::parse);
            let ms = field_u64(&object, "ms");
            let samples = field_str(&object, "b64").and_then(decode_pcm);
            let (Some(track), Some(ms), Some(samples)) = (track, ms, samples) else {
                return ParsedLine::Malformed;
            };
            if let Some(n) = object.get("n") {
                if n.as_u64() != Some(FRAME_SAMPLES as u64) {
                    return ParsedLine::Malformed;
                }
            }
            HelperMessage::Pcm { track, ms, samples }
        }
        "level" => {
            let (Some(me), Some(them)) = (field_unit(&object, "me"), field_unit(&object, "them"))
            else {
                return ParsedLine::Malformed;
            };
            HelperMessage::Level { me, them }
        }
        "warn" => {
            let Some(code) = field_str(&object, "code") else {
                return ParsedLine::Malformed;
            };
            HelperMessage::Warn(HelperWarn {
                code: code.to_string(),
                track: field_str(&object, "track").and_then(Track::parse),
                ms: field_u64(&object, "ms"),
                detail: field_str(&object, "detail").map(str::to_string),
                duration_ms: field_u64(&object, "durationMs"),
            })
        }
        "stopped" => {
            let Some(duration_ms) = field_u64(&object, "durationMs") else {
                return ParsedLine::Malformed;
            };
            let mut files = Vec::new();
            if let Some(Value::Object(listed)) = object.get("files") {
                for (track, name) in listed {
                    let (Some(track), Some(name)) = (Track::parse(track), name.as_str()) else {
                        continue;
                    };
                    if parse_audio_file_name(name).is_some_and(|(owner, _)| owner == track) {
                        files.push((track, name.to_string()));
                    }
                }
            }
            files.sort();
            let captured = object.get("captured").and_then(Value::as_object);
            let heard = |side: &str| {
                captured
                    .and_then(|sides| sides.get(side))
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            };
            HelperMessage::Stopped(HelperStopped {
                duration_ms,
                files,
                captured_me: heard("me"),
                captured_them: heard("them"),
            })
        }
        _ => return ParsedLine::Unknown,
    };
    ParsedLine::Message(message)
}

/// Move every meeting time in a message later by `shift_ms`. A restarted helper counts
/// its part's time from its own `ready`, a little after the shell chose `--start-ms`;
/// the shell adds that difference so the part's audio, warnings and end are not early.
/// `part` is left as the helper sent it (it is compared with what the helper was told).
pub fn shift_message(message: HelperMessage, shift_ms: u64) -> HelperMessage {
    if shift_ms == 0 {
        return message;
    }
    match message {
        HelperMessage::Pcm { track, ms, samples } => HelperMessage::Pcm {
            track,
            ms: ms.saturating_add(shift_ms),
            samples,
        },
        HelperMessage::Warn(mut warn) => {
            warn.ms = warn.ms.map(|ms| ms.saturating_add(shift_ms));
            HelperMessage::Warn(warn)
        }
        HelperMessage::Stopped(mut stopped) => {
            stopped.duration_ms = stopped.duration_ms.saturating_add(shift_ms);
            HelperMessage::Stopped(stopped)
        }
        other => other,
    }
}

/// Whether a frame holds anything but digital silence. A tap that runs without the
/// permission delivers exact zeros, so this (and the helper's `cleared`) is what confirms
/// the far side; the level line cannot, its floor is -60 dB.
pub fn has_sound(samples: &[f32]) -> bool {
    samples.iter().any(|sample| sample.abs() > NON_ZERO_SAMPLE)
}

/// The class of a stderr line, the only thing about stderr that may leave the app log.
/// `Some(kind)` for `ERROR <kind> ...`, with `kind` limited to the helper's own words.
pub fn stderr_error_kind(line: &str) -> Option<&'static str> {
    let rest = line.strip_prefix("ERROR ")?;
    Some(match rest.split_whitespace().next().unwrap_or_default() {
        "arguments" => "arguments",
        "write" => "write",
        "exists" => "exists",
        "permission" => "permission",
        "unsupported-os" => "unsupported-os",
        "source" => "source",
        _ => "unknown",
    })
}

// ── warnings: helper → webview ─────────────────────────────────────────────

pub const WARN_FAR_SIDE_QUIET: &str = "far-side-quiet";
pub const WARN_NO_SYSTEM_AUDIO: &str = "no-system-audio";
pub const WARN_NO_MIC: &str = "no-mic";
pub const WARN_MIC_GONE: &str = "mic-gone";
pub const WARN_GAP: &str = "gap";
pub const WARN_FILE_FAILED: &str = "file-failed";

/// Technical `no-system-audio` details. The helper appends a signed status number to
/// some of them (`tap-create--50`), so they are matched by prefix and sent without it.
const SYSTEM_AUDIO_DETAILS: &[&str] = &[
    "tap-create",
    "tap-format-unsupported",
    "no-output-device",
    "aggregate-create",
    "aggregate-output",
    "ioproc",
    "device-start",
    "scope-unresolved",
    "no-usable-cycles",
    "tap-layout-unknown",
];

const MIC_DETAILS: &[&str] = &[
    "permission",
    "no-input-device",
    "device-refused",
    "no-input-format",
    "start-failed",
];

/// One `meeting_warning` for the webview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellWarning {
    pub code: &'static str,
    pub detail: Option<&'static str>,
    pub track: Option<Track>,
    pub cleared: bool,
    pub ms: Option<u64>,
    pub duration_ms: Option<u64>,
}

impl ShellWarning {
    fn raised(code: &'static str) -> Self {
        Self {
            code,
            detail: None,
            track: None,
            cleared: false,
            ms: None,
            duration_ms: None,
        }
    }

    fn all_clear(code: &'static str, track: Option<Track>) -> Self {
        Self {
            cleared: true,
            track,
            ..Self::raised(code)
        }
    }
}

/// What one helper line means for the shell.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WarnEffects {
    /// To send as `meeting_warning`, in order.
    pub warnings: Vec<ShellWarning>,
    /// Sound from the other side is confirmed (the shell then emits `system_audio_ready`
    /// once per meeting).
    pub far_side_confirmed: bool,
    /// A side's file stopped being written: restart the helper as a new part.
    pub file_failed: bool,
    /// The chosen microphone is gone and the helper's selection is now Auto.
    pub mic_reset_to_auto: bool,
    /// For the manifest: the helper's code and the detail class, whatever was sent on.
    pub record: Option<(String, Option<String>)>,
}

fn known_detail(detail: Option<&str>, known: &[&'static str]) -> Option<&'static str> {
    let detail = detail?;
    known.iter().copied().find(|prefix| {
        detail == *prefix
            || detail
                .strip_prefix(*prefix)
                .is_some_and(|rest| rest.starts_with('-'))
    })
}

/// Which warnings are showing, so an all-clear is sent once and only for a warning that
/// was raised.
#[derive(Debug, Default)]
pub struct WarningBook {
    hint_showing: bool,
    system_audio_showing: bool,
    mic_showing: bool,
}

impl WarningBook {
    pub fn new() -> Self {
        Self::default()
    }

    /// A `warn` line from the helper.
    pub fn on_warn(&mut self, warn: &HelperWarn) -> WarnEffects {
        let mut effects = WarnEffects::default();
        let detail = warn.detail.as_deref();
        match warn.code.as_str() {
            "no-system-audio" => match detail {
                Some("silent-so-far") | Some("permission") => {
                    effects.record = Some((warn.code.clone(), Some("silent-so-far".into())));
                    if !self.hint_showing {
                        self.hint_showing = true;
                        effects.warnings.push(ShellWarning {
                            track: Some(Track::Them),
                            ..ShellWarning::raised(WARN_FAR_SIDE_QUIET)
                        });
                    }
                }
                Some("cleared") => {
                    effects.far_side_confirmed = true;
                    self.clear_hint(&mut effects);
                }
                Some("running") => {
                    if self.system_audio_showing {
                        self.system_audio_showing = false;
                        effects.warnings.push(ShellWarning::all_clear(
                            WARN_NO_SYSTEM_AUDIO,
                            Some(Track::Them),
                        ));
                    }
                }
                None => {
                    effects.record = Some((warn.code.clone(), None));
                    self.system_audio_showing = true;
                    effects.warnings.push(ShellWarning {
                        track: Some(Track::Them),
                        ..ShellWarning::raised(WARN_NO_SYSTEM_AUDIO)
                    });
                }
                Some(other) => {
                    // Unknown details are ignored: the detail is what says whether this is
                    // a failure, a hint or an all-clear.
                    if let Some(class) = known_detail(Some(other), SYSTEM_AUDIO_DETAILS) {
                        effects.record = Some((warn.code.clone(), Some(class.into())));
                        self.system_audio_showing = true;
                        effects.warnings.push(ShellWarning {
                            detail: Some(class),
                            track: Some(Track::Them),
                            ..ShellWarning::raised(WARN_NO_SYSTEM_AUDIO)
                        });
                    }
                }
            },
            "no-mic" => {
                let class = known_detail(detail, MIC_DETAILS);
                effects.record = Some((warn.code.clone(), class.map(str::to_string)));
                self.mic_showing = true;
                effects.warnings.push(ShellWarning {
                    detail: class,
                    track: Some(Track::Me),
                    ..ShellWarning::raised(WARN_NO_MIC)
                });
            }
            "mic-gone" => {
                effects.record = Some((warn.code.clone(), None));
                effects.mic_reset_to_auto = true;
                effects.warnings.push(ShellWarning {
                    track: Some(Track::Me),
                    ..ShellWarning::raised(WARN_MIC_GONE)
                });
            }
            "rate-changed" => {
                effects.record = Some((warn.code.clone(), None));
            }
            "gap" => {
                let class = known_detail(detail, &["stream-overflow", "sleep"]);
                effects.record = Some((warn.code.clone(), class.map(str::to_string)));
                effects.warnings.push(ShellWarning {
                    detail: class,
                    track: warn.track,
                    ms: warn.ms,
                    duration_ms: warn.duration_ms,
                    ..ShellWarning::raised(WARN_GAP)
                });
            }
            "file-failed" => {
                // `disk-low`: the helper stopped on purpose before the disk filled; the
                // detail lets the UI say so (other details are not passed on).
                effects.record = Some((warn.code.clone(), None));
                effects.file_failed = true;
                effects.warnings.push(ShellWarning {
                    detail: known_detail(detail, &["disk-low"]),
                    track: warn.track,
                    ms: warn.ms,
                    ..ShellWarning::raised(WARN_FILE_FAILED)
                });
            }
            _ => {}
        }
        effects
    }

    /// A `pcm` frame arrived on `track`; `sound` is [`has_sound`] of it.
    pub fn on_pcm(&mut self, track: Track, sound: bool) -> WarnEffects {
        let mut effects = WarnEffects::default();
        match track {
            Track::Me => {
                if self.mic_showing {
                    self.mic_showing = false;
                    effects
                        .warnings
                        .push(ShellWarning::all_clear(WARN_NO_MIC, Some(Track::Me)));
                }
            }
            Track::Them => {
                if sound {
                    effects.far_side_confirmed = true;
                    self.clear_hint(&mut effects);
                }
            }
        }
        effects
    }

    /// A new helper process starts with nothing showing on its side; what the webview was
    /// told is cleared so it does not keep a warning the new process will never clear.
    pub fn on_helper_restart(&mut self) -> WarnEffects {
        let mut effects = WarnEffects::default();
        self.clear_hint(&mut effects);
        if self.system_audio_showing {
            self.system_audio_showing = false;
            effects.warnings.push(ShellWarning::all_clear(
                WARN_NO_SYSTEM_AUDIO,
                Some(Track::Them),
            ));
        }
        if self.mic_showing {
            self.mic_showing = false;
            effects
                .warnings
                .push(ShellWarning::all_clear(WARN_NO_MIC, Some(Track::Me)));
        }
        effects
    }

    fn clear_hint(&mut self, effects: &mut WarnEffects) {
        if self.hint_showing {
            self.hint_showing = false;
            effects.warnings.push(ShellWarning::all_clear(
                WARN_FAR_SIDE_QUIET,
                Some(Track::Them),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame_b64(value: f32) -> String {
        let mut bytes = Vec::with_capacity(FRAME_SAMPLES * 4);
        for _ in 0..FRAME_SAMPLES {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    fn message(line: &str) -> HelperMessage {
        match parse_line(line) {
            ParsedLine::Message(message) => message,
            other => panic!("expected a message from {line:?}, got {other:?}"),
        }
    }

    fn warn(code: &str, detail: Option<&str>) -> HelperWarn {
        HelperWarn {
            code: code.into(),
            track: None,
            ms: None,
            detail: detail.map(str::to_string),
            duration_ms: None,
        }
    }

    #[test]
    fn ready_carries_tracks_and_both_clocks() {
        let line = r#"{"t":"ready","sampleRate":16000,"tracks":["me","them"],"#.to_string()
            + r#""hostTimeNs":18446744073709551615,"wallClockMs":1795000000123}"#;
        assert_eq!(
            message(&line),
            HelperMessage::Ready {
                tracks: vec![Track::Me, Track::Them],
                host_time_ns: Some(u64::MAX),
                wall_clock_ms: Some(1_795_000_000_123),
            }
        );
        // The clocks are additions: an older helper without them is still ready.
        assert_eq!(
            message(r#"{"t":"ready","sampleRate":16000,"tracks":["me"]}"#),
            HelperMessage::Ready {
                tracks: vec![Track::Me],
                host_time_ns: None,
                wall_clock_ms: None,
            }
        );
        // Any other rate would make every offset wrong.
        assert_eq!(
            parse_line(r#"{"t":"ready","sampleRate":48000,"tracks":["me"]}"#),
            ParsedLine::Malformed
        );
    }

    #[test]
    fn part_pcm_and_level_are_read_exactly() {
        assert_eq!(
            message(r#"{"t":"part","n":2,"ms":61500}"#),
            HelperMessage::Part { n: 2, ms: 61_500 }
        );
        let line = format!(
            r#"{{"t":"pcm","track":"them","ms":1200,"n":1600,"b64":"{}"}}"#,
            frame_b64(0.25)
        );
        match message(&line) {
            HelperMessage::Pcm { track, ms, samples } => {
                assert_eq!(track, Track::Them);
                assert_eq!(ms, 1_200);
                assert_eq!(samples.len(), FRAME_SAMPLES);
                assert!(samples.iter().all(|sample| *sample == 0.25));
            }
            other => panic!("not pcm: {other:?}"),
        }
        assert_eq!(
            message(r#"{"t":"level","me":0.412,"them":0}"#),
            HelperMessage::Level {
                me: 0.412,
                them: 0.0
            }
        );
        // Out-of-range levels are clamped, not refused.
        assert_eq!(
            message(r#"{"t":"level","me":1.5,"them":-0.2}"#),
            HelperMessage::Level { me: 1.0, them: 0.0 }
        );
    }

    #[test]
    fn warn_keeps_every_optional_field() {
        assert_eq!(
            message(r#"{"t":"warn","code":"gap","ms":9000,"detail":"sleep","durationMs":120000}"#),
            HelperMessage::Warn(HelperWarn {
                code: "gap".into(),
                track: None,
                ms: Some(9_000),
                detail: Some("sleep".into()),
                duration_ms: Some(120_000),
            })
        );
        assert_eq!(
            message(r#"{"t":"warn","code":"file-failed","track":"me","ms":300000}"#),
            HelperMessage::Warn(HelperWarn {
                code: "file-failed".into(),
                track: Some(Track::Me),
                ms: Some(300_000),
                detail: None,
                duration_ms: None,
            })
        );
        // A code this shell has never heard of is still a well-formed warn line.
        assert!(matches!(
            message(r#"{"t":"warn","code":"brand-new","extra":{"a":1}}"#),
            HelperMessage::Warn(_)
        ));
    }

    #[test]
    fn stopped_lists_only_the_helpers_own_file_names() {
        let line = r#"{"t":"stopped","durationMs":3600000,"#.to_string()
            + r#""files":{"me":"me.2.m4a","them":"../them.m4a","other":"x.m4a"},"#
            + r#""captured":{"me":true,"them":false}}"#;
        assert_eq!(
            message(&line),
            HelperMessage::Stopped(HelperStopped {
                duration_ms: 3_600_000,
                files: vec![(Track::Me, "me.2.m4a".into())],
                captured_me: true,
                captured_them: false,
            })
        );
        // `captured` is an addition; without it nothing is claimed.
        assert_eq!(
            message(r#"{"t":"stopped","durationMs":5,"files":{"them":"them.m4a"}}"#),
            HelperMessage::Stopped(HelperStopped {
                duration_ms: 5,
                files: vec![(Track::Them, "them.m4a".into())],
                captured_me: false,
                captured_them: false,
            })
        );
    }

    #[test]
    fn unknown_types_and_fields_are_skipped_and_damage_is_counted() {
        assert_eq!(
            parse_line(r#"{"t":"probe","systemAudio":"granted"}"#),
            ParsedLine::Unknown
        );
        assert_eq!(
            parse_line(r#"{"t":"future","x":[1,2,3]}"#),
            ParsedLine::Unknown
        );
        assert!(matches!(
            parse_line(r#"{"t":"part","n":1,"ms":10,"somethingNew":true}"#),
            ParsedLine::Message(HelperMessage::Part { n: 1, ms: 10 })
        ));
        assert_eq!(parse_line("   "), ParsedLine::Empty);
        for damaged in [
            "/tmp/permagent-audiocap-1/sysaudio_0001.wav",
            "{",
            "[1,2]",
            "42",
            r#"{"no":"type"}"#,
            r#"{"t":7}"#,
            r#"{"t":"part","n":1}"#,
            r#"{"t":"part","n":-1,"ms":0}"#,
            r#"{"t":"level","me":"loud","them":0}"#,
            r#"{"t":"warn"}"#,
            r#"{"t":"stopped"}"#,
            r#"{"t":"pcm","track":"me","ms":0,"n":1600,"b64":"AAAA"}"#,
            r#"{"t":"pcm","track":"me","ms":0,"n":1600,"b64":"not base64!"}"#,
            r#"{"t":"pcm","track":"us","ms":0,"n":1600,"b64":""}"#,
        ] {
            assert_eq!(parse_line(damaged), ParsedLine::Malformed, "{damaged}");
        }
        // The right bytes under the wrong count are damage too.
        let wrong_count = format!(
            r#"{{"t":"pcm","track":"me","ms":0,"n":800,"b64":"{}"}}"#,
            frame_b64(0.0)
        );
        assert_eq!(parse_line(&wrong_count), ParsedLine::Malformed);
    }

    #[test]
    fn audio_file_names_are_the_helpers_and_nothing_else() {
        assert_eq!(parse_audio_file_name("me.m4a"), Some((Track::Me, 0)));
        assert_eq!(parse_audio_file_name("them.m4a"), Some((Track::Them, 0)));
        assert_eq!(parse_audio_file_name("me.1.m4a"), Some((Track::Me, 1)));
        assert_eq!(
            parse_audio_file_name("them.9999.m4a"),
            Some((Track::Them, 9_999))
        );
        for other in [
            "me.0.m4a",
            "me.01.m4a",
            "me.10000.m4a",
            "me..m4a",
            "me.1.2.m4a",
            "us.m4a",
            "me.m4a.tmp",
            "../me.m4a",
            "me.wav",
            "manifest.json",
            ".permagent-audiocap.part0.lock",
        ] {
            assert_eq!(parse_audio_file_name(other), None, "{other}");
        }
    }

    #[test]
    fn a_restarted_parts_times_are_all_moved_together() {
        let pcm = HelperMessage::Pcm {
            track: Track::Them,
            ms: 61_000,
            samples: vec![0.5; FRAME_SAMPLES],
        };
        assert_eq!(
            shift_message(pcm.clone(), 420),
            HelperMessage::Pcm {
                track: Track::Them,
                ms: 61_420,
                samples: vec![0.5; FRAME_SAMPLES],
            }
        );
        // Nothing to add: the message is untouched (part 0, always).
        assert_eq!(shift_message(pcm.clone(), 0), pcm);

        let gap = HelperWarn {
            track: Some(Track::Me),
            ms: Some(70_000),
            ..warn("gap", None)
        };
        match shift_message(HelperMessage::Warn(gap), 420) {
            HelperMessage::Warn(moved) => {
                assert_eq!(moved.ms, Some(70_420));
                assert_eq!(moved.track, Some(Track::Me));
            }
            other => panic!("not a warning: {other:?}"),
        }
        // A warning without a time has none afterwards either.
        let timeless = shift_message(HelperMessage::Warn(warn("mic-gone", None)), 420);
        assert_eq!(timeless, HelperMessage::Warn(warn("mic-gone", None)));

        let stopped = HelperStopped {
            duration_ms: 900_000,
            files: vec![(Track::Me, "me.1.m4a".into())],
            captured_me: true,
            captured_them: false,
        };
        match shift_message(HelperMessage::Stopped(stopped), 420) {
            HelperMessage::Stopped(moved) => {
                assert_eq!(moved.duration_ms, 900_420);
                assert_eq!(moved.files, vec![(Track::Me, "me.1.m4a".to_string())]);
            }
            other => panic!("not stopped: {other:?}"),
        }
        // What the helper says about its own part is compared as it was sent, and
        // levels and `ready` carry no meeting time.
        let part = HelperMessage::Part { n: 1, ms: 61_000 };
        assert_eq!(shift_message(part.clone(), 420), part);
        let level = HelperMessage::Level { me: 0.5, them: 0.0 };
        assert_eq!(shift_message(level.clone(), 420), level);
    }

    #[test]
    fn only_real_sound_confirms_the_far_side() {
        assert!(!has_sound(&[0.0; 64]));
        assert!(!has_sound(&[1.0e-9, -1.0e-9]));
        assert!(has_sound(&[0.0, 0.0, -0.001]));
    }

    #[test]
    fn stderr_gives_up_a_class_and_never_its_text() {
        assert_eq!(
            stderr_error_kind("ERROR exists /Users/ana/x/me.m4a"),
            Some("exists")
        );
        assert_eq!(
            stderr_error_kind("ERROR unsupported-os needs 14.4"),
            Some("unsupported-os")
        );
        assert_eq!(
            stderr_error_kind("ERROR something-new Ana's AirPods"),
            Some("unknown")
        );
        assert_eq!(
            stderr_error_kind("WARN microphone Ana's AirPods went away"),
            None
        );
        assert_eq!(
            stderr_error_kind("READY PERMAGENT_AUDIOCAP_PROTOCOL_V2 sides=both"),
            None
        );
    }

    #[test]
    fn silence_and_permission_are_one_soft_hint_that_clears_once() {
        let mut book = WarningBook::new();
        let raised = book.on_warn(&warn("no-system-audio", Some("silent-so-far")));
        assert_eq!(raised.warnings.len(), 1);
        assert_eq!(raised.warnings[0].code, WARN_FAR_SIDE_QUIET);
        assert!(!raised.warnings[0].cleared);
        assert!(!raised.far_side_confirmed);
        // The reserved `permission` detail is the same hint, and is not shown twice.
        let again = book.on_warn(&warn("no-system-audio", Some("permission")));
        assert!(again.warnings.is_empty());
        assert_eq!(
            again.record,
            Some((
                "no-system-audio".to_string(),
                Some("silent-so-far".to_string())
            ))
        );

        let cleared = book.on_warn(&warn("no-system-audio", Some("cleared")));
        assert!(cleared.far_side_confirmed);
        assert_eq!(cleared.warnings.len(), 1);
        assert_eq!(cleared.warnings[0].code, WARN_FAR_SIDE_QUIET);
        assert!(cleared.warnings[0].cleared);
        // A second all-clear has nothing left to clear but still confirms the far side.
        let repeat = book.on_warn(&warn("no-system-audio", Some("cleared")));
        assert!(repeat.warnings.is_empty());
        assert!(repeat.far_side_confirmed);
    }

    #[test]
    fn the_first_far_sound_is_an_all_clear_too() {
        let mut book = WarningBook::new();
        book.on_warn(&warn("no-system-audio", Some("silent-so-far")));
        let zeros = book.on_pcm(Track::Them, false);
        assert!(zeros.warnings.is_empty());
        assert!(
            !zeros.far_side_confirmed,
            "a tap without permission delivers zeros"
        );
        let sound = book.on_pcm(Track::Them, true);
        assert!(sound.far_side_confirmed);
        assert_eq!(sound.warnings.len(), 1);
        assert!(sound.warnings[0].cleared);
        assert_eq!(sound.warnings[0].code, WARN_FAR_SIDE_QUIET);
        // The helper's own `cleared`, a moment later, is not shown again.
        assert!(book
            .on_warn(&warn("no-system-audio", Some("cleared")))
            .warnings
            .is_empty());
    }

    #[test]
    fn technical_failures_lose_their_status_number_and_clear_on_running() {
        let mut book = WarningBook::new();
        let failed = book.on_warn(&warn("no-system-audio", Some("tap-create--50")));
        assert_eq!(failed.warnings[0].code, WARN_NO_SYSTEM_AUDIO);
        assert_eq!(failed.warnings[0].detail, Some("tap-create"));
        assert!(!failed.far_side_confirmed);
        let other = book.on_warn(&warn("no-system-audio", Some("no-usable-cycles")));
        assert_eq!(other.warnings[0].detail, Some("no-usable-cycles"));

        let running = book.on_warn(&warn("no-system-audio", Some("running")));
        assert_eq!(running.warnings.len(), 1);
        assert_eq!(running.warnings[0].code, WARN_NO_SYSTEM_AUDIO);
        assert!(running.warnings[0].cleared);
        assert!(
            !running.far_side_confirmed,
            "running says cycles, not sound"
        );
        assert!(book
            .on_warn(&warn("no-system-audio", Some("running")))
            .warnings
            .is_empty());
    }

    #[test]
    fn running_does_not_clear_the_soft_hint_and_cleared_does_not_clear_a_failure() {
        let mut book = WarningBook::new();
        book.on_warn(&warn("no-system-audio", Some("silent-so-far")));
        assert!(book
            .on_warn(&warn("no-system-audio", Some("running")))
            .warnings
            .is_empty());
        book.on_warn(&warn("no-system-audio", Some("ioproc-1852797029")));
        let cleared = book.on_warn(&warn("no-system-audio", Some("cleared")));
        assert_eq!(cleared.warnings.len(), 1);
        assert_eq!(cleared.warnings[0].code, WARN_FAR_SIDE_QUIET);
    }

    #[test]
    fn unknown_codes_and_unknown_system_audio_details_are_ignored() {
        let mut book = WarningBook::new();
        assert_eq!(
            book.on_warn(&warn("brand-new", None)),
            WarnEffects::default()
        );
        assert_eq!(
            book.on_warn(&warn("no-system-audio", Some("something-new"))),
            WarnEffects::default()
        );
        // `tap-created` is not `tap-create` plus a status.
        assert_eq!(
            book.on_warn(&warn("no-system-audio", Some("tap-created"))),
            WarnEffects::default()
        );
        // A microphone warning with a new detail is still a microphone warning.
        let mic = book.on_warn(&warn("no-mic", Some("something-new")));
        assert_eq!(mic.warnings[0].code, WARN_NO_MIC);
        assert_eq!(mic.warnings[0].detail, None);
    }

    #[test]
    fn microphone_warnings_clear_when_its_audio_returns() {
        let mut book = WarningBook::new();
        let raised = book.on_warn(&warn("no-mic", Some("device-refused")));
        assert_eq!(raised.warnings[0].detail, Some("device-refused"));
        assert!(book.on_pcm(Track::Them, true).warnings.is_empty());
        let back = book.on_pcm(Track::Me, false);
        assert_eq!(back.warnings.len(), 1);
        assert_eq!(back.warnings[0].code, WARN_NO_MIC);
        assert!(back.warnings[0].cleared);
        assert!(book.on_pcm(Track::Me, true).warnings.is_empty());

        let gone = book.on_warn(&warn("mic-gone", None));
        assert!(gone.mic_reset_to_auto);
        assert_eq!(gone.warnings[0].code, WARN_MIC_GONE);
    }

    #[test]
    fn file_failed_asks_for_a_new_part_and_rate_changes_are_only_recorded() {
        let mut book = WarningBook::new();
        let failed = book.on_warn(&HelperWarn {
            track: Some(Track::Them),
            ms: Some(42_000),
            ..warn("file-failed", None)
        });
        assert!(failed.file_failed);
        assert_eq!(failed.warnings[0].code, WARN_FILE_FAILED);
        assert_eq!(failed.warnings[0].track, Some(Track::Them));
        assert_eq!(failed.warnings[0].ms, Some(42_000));

        let rate = book.on_warn(&warn("rate-changed", None));
        assert!(rate.warnings.is_empty());
        assert_eq!(rate.record, Some(("rate-changed".to_string(), None)));

        let sleep = book.on_warn(&HelperWarn {
            ms: Some(9_000),
            duration_ms: Some(120_000),
            ..warn("gap", Some("sleep"))
        });
        assert_eq!(sleep.warnings[0].code, WARN_GAP);
        assert_eq!(sleep.warnings[0].detail, Some("sleep"));
        assert_eq!(sleep.warnings[0].duration_ms, Some(120_000));
    }

    #[test]
    fn a_new_helper_process_clears_what_the_old_one_raised() {
        let mut book = WarningBook::new();
        book.on_warn(&warn("no-system-audio", Some("silent-so-far")));
        book.on_warn(&warn("no-system-audio", Some("device-start-1")));
        book.on_warn(&warn("no-mic", Some("start-failed")));
        let cleared = book.on_helper_restart();
        let codes: Vec<_> = cleared
            .warnings
            .iter()
            .map(|w| (w.code, w.cleared))
            .collect();
        assert_eq!(
            codes,
            vec![
                (WARN_FAR_SIDE_QUIET, true),
                (WARN_NO_SYSTEM_AUDIO, true),
                (WARN_NO_MIC, true)
            ]
        );
        assert!(!cleared.far_side_confirmed);
        assert!(book.on_helper_restart().warnings.is_empty());
    }
}
