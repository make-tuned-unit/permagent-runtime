//! What the shell does when the recorder helper goes away or a side's file fails.
//!
//! Pure: no process, no clock (the caller passes a monotonic `now_ms`).
//!
//! The helper is a separate process so that capture can fail without taking the app (or
//! the meeting) with it. When it exits without having been asked to, the shell starts it
//! again as the next PART of the same meeting: `--part <n> --start-ms <meeting time where
//! the audio ended>`. A part writes its own files (`me.<n>.m4a`, `them.<n>.m4a`) and never
//! touches earlier ones.
//!
//!   - A crash is any exit the shell did not ask for that is not a refusal: a signal, an
//!     exit after `ready`, a clean exit nobody requested (the helper also stops when its
//!     stdout closes or something else signals it).
//!   - The shell gives up only on a third crash within two minutes. Two crashes and then
//!     two healthy minutes start the count again.
//!   - A refusal is the helper saying it cannot record at all with what it was given:
//!     exit 2 (microphone refused with `--sides mic`), exit 3 (system audio below macOS
//!     14.4), or exit 1 before `ready` (bad arguments, unusable folder). Starting it again
//!     the same way would get the same answer, so a refusal ends the recording at once.
//!   - Exit 1 before `ready` with `ERROR exists` means the part's files or lock are
//!     already there (a part the shell lost track of). The next part number is tried; it
//!     counts as a crash so it cannot loop.
//!   - `file-failed` on a side also starts a new part (the helper is stopped cleanly
//!     first). That too is bounded: after three within two minutes the shell stops
//!     trying and keeps the recording running for the transcript, without retained audio.
//!
//! Part numbers only go up. The first free number comes from the meeting folder, so a
//! number is never reused even if a manifest was lost.

use std::collections::VecDeque;

/// The window in which a third crash ends the recording.
pub const CRASH_WINDOW_MS: u64 = 120_000;
/// How many crashes inside the window end the recording.
pub const CRASHES_TO_GIVE_UP: usize = 3;
/// The helper accepts parts 0..=9999.
pub const MAX_PART: u32 = 9_999;

/// Why the helper refused to record. The words are the `reason` of `meeting_state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Exit 2: the microphone is refused and it was the only side asked for.
    MicPermission,
    /// Exit 3: a system side below macOS 14.4.
    UnsupportedOs,
    /// Exit 1 before `ready`, `ERROR arguments`: shell and helper disagree.
    Arguments,
    /// Exit 1 before `ready`, `ERROR write`: the meeting folder cannot be used.
    AudioFolder,
    /// Exit 1 before `ready` with no known reason.
    Other,
}

impl Refusal {
    pub fn reason(self) -> &'static str {
        match self {
            Refusal::MicPermission => "mic-permission",
            Refusal::UnsupportedOs => "unsupported-os",
            Refusal::Arguments => "helper-arguments",
            Refusal::AudioFolder => "audio-folder",
            Refusal::Other => "helper-refused",
        }
    }
}

/// An exit the shell did not ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnexpectedExit {
    Crash,
    /// The part's files or lock already exist: try the next part number.
    PartTaken,
    Refused(Refusal),
}

/// Classify an exit that happened without a stop request. `code` is `None` for a
/// signal; `error_kind` is the class of the helper's last `ERROR` line, if it wrote one.
pub fn classify_unexpected_exit(
    code: Option<i32>,
    ready_seen: bool,
    error_kind: Option<&str>,
) -> UnexpectedExit {
    match code {
        Some(2) => UnexpectedExit::Refused(Refusal::MicPermission),
        Some(3) => UnexpectedExit::Refused(Refusal::UnsupportedOs),
        Some(1) if !ready_seen => match error_kind {
            Some("exists") => UnexpectedExit::PartTaken,
            Some("permission") => UnexpectedExit::Refused(Refusal::MicPermission),
            Some("unsupported-os") => UnexpectedExit::Refused(Refusal::UnsupportedOs),
            Some("arguments") => UnexpectedExit::Refused(Refusal::Arguments),
            Some("write") => UnexpectedExit::Refused(Refusal::AudioFolder),
            _ => UnexpectedExit::Refused(Refusal::Other),
        },
        _ => UnexpectedExit::Crash,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartDecision {
    /// Start the helper again with `--part part --start-ms start_ms`.
    Restart { part: u32, start_ms: u64 },
    /// Do not start it again.
    GiveUp,
}

/// The restart-as-part state machine for one meeting.
#[derive(Debug)]
pub struct RestartPolicy {
    crashes: VecDeque<u64>,
    file_failures: VecDeque<u64>,
    next_part: u32,
}

fn within_budget(events: &mut VecDeque<u64>, now_ms: u64) -> bool {
    while events
        .front()
        .is_some_and(|at| now_ms.saturating_sub(*at) >= CRASH_WINDOW_MS)
    {
        events.pop_front();
    }
    events.push_back(now_ms);
    events.len() < CRASHES_TO_GIVE_UP
}

impl RestartPolicy {
    /// `first_restart_part` is the lowest part number a restart may use: one more than
    /// the highest part that has ever written into the meeting folder.
    pub fn new(first_restart_part: u32) -> Self {
        Self {
            crashes: VecDeque::new(),
            file_failures: VecDeque::new(),
            next_part: first_restart_part.max(1),
        }
    }

    /// The part number the next restart would get.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn next_part(&self) -> u32 {
        self.next_part
    }

    fn take_part(&mut self, start_ms: u64) -> RestartDecision {
        if self.next_part > MAX_PART {
            return RestartDecision::GiveUp;
        }
        let part = self.next_part;
        self.next_part += 1;
        RestartDecision::Restart { part, start_ms }
    }

    /// The helper exited without being asked to (a crash, or a part that was taken).
    /// `audio_end_ms` is the meeting time at which its audio ended.
    pub fn on_crash(&mut self, now_ms: u64, audio_end_ms: u64) -> RestartDecision {
        if !within_budget(&mut self.crashes, now_ms) {
            return RestartDecision::GiveUp;
        }
        self.take_part(audio_end_ms)
    }

    /// A side's file stopped being written. `GiveUp` here means "leave the helper
    /// running": the live stream carries on, only the retained file is lost.
    pub fn on_file_failed(&mut self, now_ms: u64, audio_end_ms: u64) -> RestartDecision {
        if !within_budget(&mut self.file_failures, now_ms) {
            return RestartDecision::GiveUp;
        }
        self.take_part(audio_end_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_third_crash_within_two_minutes_gives_up() {
        let mut policy = RestartPolicy::new(1);
        assert_eq!(
            policy.on_crash(10_000, 9_800),
            RestartDecision::Restart {
                part: 1,
                start_ms: 9_800
            }
        );
        assert_eq!(
            policy.on_crash(70_000, 69_500),
            RestartDecision::Restart {
                part: 2,
                start_ms: 69_500
            }
        );
        // 119.999 s after the first crash: all three are inside the window.
        assert_eq!(policy.on_crash(129_999, 129_000), RestartDecision::GiveUp);
    }

    #[test]
    fn a_crash_after_two_healthy_minutes_restarts() {
        let mut policy = RestartPolicy::new(1);
        assert!(matches!(
            policy.on_crash(0, 0),
            RestartDecision::Restart { part: 1, .. }
        ));
        assert!(matches!(
            policy.on_crash(5_000, 4_000),
            RestartDecision::Restart { part: 2, .. }
        ));
        // Exactly two minutes after the second crash both earlier ones are forgotten.
        assert_eq!(
            policy.on_crash(125_000, 124_000),
            RestartDecision::Restart {
                part: 3,
                start_ms: 124_000
            }
        );
        // The count starts again from that crash.
        assert!(matches!(
            policy.on_crash(130_000, 129_000),
            RestartDecision::Restart { part: 4, .. }
        ));
        assert_eq!(policy.on_crash(135_000, 134_000), RestartDecision::GiveUp);
    }

    #[test]
    fn a_crash_a_minute_keeps_restarting_for_ever() {
        // One crash every 61 s is never three within 120 s.
        let mut policy = RestartPolicy::new(1);
        for index in 0..50_u64 {
            let now = index * 61_000;
            assert_eq!(
                policy.on_crash(now, now),
                RestartDecision::Restart {
                    part: index as u32 + 1,
                    start_ms: now
                }
            );
        }
    }

    #[test]
    fn part_numbers_only_go_up_and_start_after_what_the_folder_holds() {
        // The folder already holds parts up to 4 (a manifest was lost): restarts begin at 5.
        let mut policy = RestartPolicy::new(5);
        assert_eq!(policy.next_part(), 5);
        assert_eq!(
            policy.on_crash(1_000, 900),
            RestartDecision::Restart {
                part: 5,
                start_ms: 900
            }
        );
        // A file failure takes the next number from the same counter.
        assert_eq!(
            policy.on_file_failed(2_000, 1_900),
            RestartDecision::Restart {
                part: 6,
                start_ms: 1_900
            }
        );
        assert_eq!(policy.next_part(), 7);
        // Part 0 is the first run of a meeting and is never a restart.
        assert_eq!(RestartPolicy::new(0).next_part(), 1);
    }

    #[test]
    fn the_helper_has_no_part_beyond_9999() {
        let mut policy = RestartPolicy::new(MAX_PART);
        assert_eq!(
            policy.on_crash(0, 0),
            RestartDecision::Restart {
                part: MAX_PART,
                start_ms: 0
            }
        );
        assert_eq!(policy.on_crash(500_000, 0), RestartDecision::GiveUp);
    }

    #[test]
    fn file_failures_have_their_own_budget() {
        let mut policy = RestartPolicy::new(1);
        // Two crashes do not use up the file-failure budget, and the other way round.
        assert!(matches!(
            policy.on_crash(0, 0),
            RestartDecision::Restart { .. }
        ));
        assert!(matches!(
            policy.on_crash(1_000, 0),
            RestartDecision::Restart { .. }
        ));
        assert!(matches!(
            policy.on_file_failed(2_000, 0),
            RestartDecision::Restart { part: 3, .. }
        ));
        assert!(matches!(
            policy.on_file_failed(3_000, 0),
            RestartDecision::Restart { part: 4, .. }
        ));
        // A full disk fails every new part at once: the third failure stops the retries.
        assert_eq!(policy.on_file_failed(4_000, 0), RestartDecision::GiveUp);
        // Much later the disk has room again.
        assert!(matches!(
            policy.on_file_failed(400_000, 0),
            RestartDecision::Restart { part: 5, .. }
        ));
    }

    #[test]
    fn refusals_are_not_crashes() {
        use UnexpectedExit::{Crash, PartTaken, Refused};
        assert_eq!(
            classify_unexpected_exit(Some(2), false, Some("permission")),
            Refused(Refusal::MicPermission)
        );
        assert_eq!(
            classify_unexpected_exit(Some(3), false, Some("unsupported-os")),
            Refused(Refusal::UnsupportedOs)
        );
        assert_eq!(
            classify_unexpected_exit(Some(1), false, Some("arguments")),
            Refused(Refusal::Arguments)
        );
        assert_eq!(
            classify_unexpected_exit(Some(1), false, Some("write")),
            Refused(Refusal::AudioFolder)
        );
        assert_eq!(
            classify_unexpected_exit(Some(1), false, None),
            Refused(Refusal::Other)
        );
        assert_eq!(
            classify_unexpected_exit(Some(1), false, Some("exists")),
            PartTaken
        );
        // After `ready` the same exit code is a recording that broke, not a refusal.
        assert_eq!(
            classify_unexpected_exit(Some(1), true, Some("write")),
            Crash
        );
        // A signal, an unfinished file, and a clean exit nobody asked for.
        assert_eq!(classify_unexpected_exit(None, true, None), Crash);
        assert_eq!(
            classify_unexpected_exit(Some(4), true, Some("write")),
            Crash
        );
        assert_eq!(classify_unexpected_exit(Some(0), true, None), Crash);
        assert_eq!(classify_unexpected_exit(Some(0), false, None), Crash);
        assert_eq!(Refusal::UnsupportedOs.reason(), "unsupported-os");
        assert_eq!(Refusal::MicPermission.reason(), "mic-permission");
    }
}
