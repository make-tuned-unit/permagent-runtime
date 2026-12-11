//! Cuts one side of a meeting into speech chunks for live transcription.
//!
//! Pure: no I/O, no clock. Input is the helper's `pcm` frames for ONE track (1,600 float
//! samples at 16 kHz, 100 ms, each with the meeting time `ms` of its first sample).
//! Output is [`Chunk`]s: `offset_ms` is the meeting time of the chunk's first sample.
//!
//! Rules (Node 0b of docs/orchestrator/MEETINGS_AGENT_DAG_2026-11-18.md):
//!   - Energy gate on 100 ms windows (one frame is one window). The gate is the mean of
//!     the quietest tenth of the last minute of windows, times 1.5, kept within
//!     0.0015..0.02 RMS. A window above the gate is speech; a window above twice the gate
//!     is "clearly loud" and counts towards `clear_ms`, which the daemon uses to tell a
//!     faint chunk (under 300 ms) from a spoken one.
//!   - A chunk starts at the first speech window, with up to 300 ms of the audio just
//!     before it so a word's onset is not clipped.
//!   - A chunk ends after 1 s of silence (300 ms of that silence is kept as a tail), or
//!     when it reaches 15 s: it is then cut at the quietest window of its last 2 s, and
//!     the audio from that window on starts the next chunk.
//!   - A jump in `ms` (pause, device switch, sleep, a new helper part) ends the current
//!     chunk: a chunk never spans missing time, so `offset_ms` plus a position inside the
//!     chunk is always the meeting time of that sample.
//!   - Chunks never overlap. A frame that starts before the end of audio already taken
//!     is dropped whole and counted.
//!   - A chunk with less than 200 ms of speech windows is not emitted (a click, a cough
//!     of the fan). Its audio is still in the retained file.
//!
//! [`ChunkQueue`] is the bounded wait between the chunker and the transcription pump:
//! more than three minutes of audio waiting drops the oldest chunks (the caller records
//! them for a later backfill and raises `falling-behind`).

use std::collections::VecDeque;

use crate::meeting_protocol::{Track, FRAME_SAMPLES};

/// One frame, one gate window.
pub const FRAME_MS: u64 = 100;
/// Windows of history behind the gate: one minute.
const GATE_HISTORY_FRAMES: usize = 600;
const GATE_FACTOR: f32 = 1.5;
const GATE_MIN: f32 = 0.0015;
const GATE_MAX: f32 = 0.02;
/// A window this many times over the gate is clearly loud.
const CLEAR_FACTOR: f32 = 2.0;
/// 1 s of silence ends a chunk.
const SILENCE_END_FRAMES: usize = 10;
/// 15 s is the longest a chunk may grow before it is cut.
const MAX_CHUNK_FRAMES: usize = 150;
/// The forced cut is looked for in the last 2 s.
const CUT_SEARCH_FRAMES: usize = 20;
/// Audio kept from before the first speech window.
const PRE_ROLL_FRAMES: usize = 3;
/// Silence kept after the last speech window.
const TAIL_FRAMES: usize = 3;
/// Fewer speech windows than this is not worth a transcription request.
const MIN_SPEECH_FRAMES: usize = 2;
/// The most audio that may wait for transcription, per track.
pub const QUEUE_LIMIT_MS: u64 = 180_000;

/// A stretch of one side's audio, ready to transcribe.
#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    pub track: Track,
    /// Meeting time of the first sample.
    pub offset_ms: u64,
    /// 16 kHz mono; always a whole number of 100 ms frames.
    pub samples: Vec<f32>,
    /// Milliseconds of clearly-loud windows.
    pub clear_ms: u64,
}

impl Chunk {
    pub fn duration_ms(&self) -> u64 {
        (self.samples.len() / FRAME_SAMPLES) as u64 * FRAME_MS
    }

    pub fn end_ms(&self) -> u64 {
        self.offset_ms + self.duration_ms()
    }
}

struct Frame {
    ms: u64,
    rms: f32,
    speech: bool,
    clear: bool,
    samples: Vec<f32>,
}

fn frame_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sum = 0.0_f64;
    for sample in samples {
        let value = f64::from(*sample);
        if value.is_finite() {
            sum += value * value;
        }
    }
    let rms = (sum / samples.len() as f64).sqrt() as f32;
    if rms.is_finite() {
        rms
    } else {
        0.0
    }
}

/// The gate for a history of window levels.
fn gate_for(history: &VecDeque<f32>) -> f32 {
    if history.is_empty() {
        return GATE_MIN;
    }
    let mut sorted: Vec<f32> = history.iter().copied().collect();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let tenth = (sorted.len() / 10).max(1);
    let mean = sorted[..tenth].iter().sum::<f32>() / tenth as f32;
    (mean * GATE_FACTOR).clamp(GATE_MIN, GATE_MAX)
}

/// The chunker for one track.
pub struct Chunker {
    track: Track,
    history: VecDeque<f32>,
    gate: f32,
    /// The last few frames while no chunk is open, contiguous with the next frame.
    pre_roll: VecDeque<Frame>,
    /// The chunk being built; contiguous frames.
    open: Vec<Frame>,
    /// Silent frames at the end of `open`.
    trailing_silence: usize,
    /// Meeting time right after the last frame taken; a frame before it overlaps.
    next_ms: Option<u64>,
    /// End of the last chunk emitted, for the no-overlap guarantee.
    emitted_end_ms: u64,
    dropped_overlapping: u64,
    dropped_misshapen: u64,
}

impl Chunker {
    pub fn new(track: Track) -> Self {
        Self {
            track,
            history: VecDeque::with_capacity(GATE_HISTORY_FRAMES + 1),
            gate: GATE_MIN,
            pre_roll: VecDeque::with_capacity(PRE_ROLL_FRAMES + 1),
            open: Vec::new(),
            trailing_silence: 0,
            next_ms: None,
            emitted_end_ms: 0,
            dropped_overlapping: 0,
            dropped_misshapen: 0,
        }
    }

    /// The current gate, in RMS.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn gate(&self) -> f32 {
        self.gate
    }

    /// Whether a chunk is being built (the caller flushes it when frames stop coming).
    pub fn has_open_chunk(&self) -> bool {
        !self.open.is_empty()
    }

    /// Meeting time right after the last frame taken, if any frame was.
    pub fn audio_end_ms(&self) -> Option<u64> {
        self.next_ms
    }

    /// Frames dropped because they started before audio already taken.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn dropped_overlapping(&self) -> u64 {
        self.dropped_overlapping
    }

    /// Frames dropped because they were not exactly 1,600 samples.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn dropped_misshapen(&self) -> u64 {
        self.dropped_misshapen
    }

    /// Take one frame. Returns the chunks its arrival completed: none, usually.
    pub fn push(&mut self, ms: u64, samples: &[f32]) -> Vec<Chunk> {
        let mut finished = Vec::new();
        if samples.len() != FRAME_SAMPLES {
            self.dropped_misshapen += 1;
            return finished;
        }
        if let Some(expected) = self.next_ms {
            if ms < expected {
                self.dropped_overlapping += 1;
                return finished;
            }
            if ms > expected {
                // Missing time: what was being built ends here.
                finished.extend(self.flush());
            }
        }
        self.next_ms = Some(ms + FRAME_MS);

        let rms = frame_rms(samples);
        self.history.push_back(rms);
        if self.history.len() > GATE_HISTORY_FRAMES {
            self.history.pop_front();
        }
        self.gate = gate_for(&self.history);
        let frame = Frame {
            ms,
            rms,
            speech: rms > self.gate,
            clear: rms > self.gate * CLEAR_FACTOR,
            samples: samples.to_vec(),
        };

        if self.open.is_empty() {
            if frame.speech {
                self.open.extend(self.pre_roll.drain(..));
                self.open.push(frame);
                self.trailing_silence = 0;
            } else {
                self.pre_roll.push_back(frame);
                if self.pre_roll.len() > PRE_ROLL_FRAMES {
                    self.pre_roll.pop_front();
                }
            }
            return finished;
        }

        if frame.speech {
            self.trailing_silence = 0;
        } else {
            self.trailing_silence += 1;
        }
        self.open.push(frame);

        if self.trailing_silence >= SILENCE_END_FRAMES {
            finished.extend(self.end_on_silence());
        } else if self.open.len() >= MAX_CHUNK_FRAMES {
            finished.extend(self.cut_at_quietest());
        }
        finished
    }

    /// End whatever is being built (a gap, a pause, the end of the meeting). The frames
    /// kept as pre-roll are forgotten too: the next frame may be far away in time.
    pub fn flush(&mut self) -> Option<Chunk> {
        self.pre_roll.clear();
        if self.open.is_empty() {
            return None;
        }
        let keep = self.open.len() - self.trailing_silence + self.trailing_silence.min(TAIL_FRAMES);
        self.open.truncate(keep);
        self.trailing_silence = 0;
        let frames = std::mem::take(&mut self.open);
        self.emit(frames)
    }

    fn end_on_silence(&mut self) -> Option<Chunk> {
        let keep = self.open.len() - self.trailing_silence + TAIL_FRAMES.min(self.trailing_silence);
        let mut rest = self.open.split_off(keep);
        // The silence left over is the next chunk's pre-roll: it is contiguous with the
        // next frame and is not part of the chunk that just ended.
        while rest.len() > PRE_ROLL_FRAMES {
            rest.remove(0);
        }
        self.pre_roll = rest.into();
        self.trailing_silence = 0;
        let frames = std::mem::take(&mut self.open);
        self.emit(frames)
    }

    fn cut_at_quietest(&mut self) -> Option<Chunk> {
        let search_from = self.open.len().saturating_sub(CUT_SEARCH_FRAMES).max(1);
        let mut cut = search_from;
        for index in search_from..self.open.len() {
            if self.open[index].rms < self.open[cut].rms {
                cut = index;
            }
        }
        // The quietest window starts the next chunk, so nothing is lost and nothing is
        // sent twice.
        let rest = self.open.split_off(cut);
        let frames = std::mem::replace(&mut self.open, rest);
        self.trailing_silence = self
            .open
            .iter()
            .rev()
            .take_while(|frame| !frame.speech)
            .count();
        self.emit(frames)
    }

    fn emit(&mut self, frames: Vec<Frame>) -> Option<Chunk> {
        let first = frames.first()?;
        let offset_ms = first.ms;
        let speech = frames.iter().filter(|frame| frame.speech).count();
        if speech < MIN_SPEECH_FRAMES || offset_ms < self.emitted_end_ms {
            return None;
        }
        let clear = frames.iter().filter(|frame| frame.clear).count();
        let mut samples = Vec::with_capacity(frames.len() * FRAME_SAMPLES);
        for frame in &frames {
            samples.extend_from_slice(&frame.samples);
        }
        let chunk = Chunk {
            track: self.track,
            offset_ms,
            samples,
            clear_ms: clear as u64 * FRAME_MS,
        };
        self.emitted_end_ms = chunk.end_ms();
        Some(chunk)
    }
}

/// Chunks waiting for transcription on one track. Bounded by audio time, not by count.
pub struct ChunkQueue {
    waiting: VecDeque<Chunk>,
    waiting_ms: u64,
    limit_ms: u64,
}

impl ChunkQueue {
    pub fn new(limit_ms: u64) -> Self {
        Self {
            waiting: VecDeque::new(),
            waiting_ms: 0,
            limit_ms,
        }
    }

    /// Add a chunk. Returns the oldest chunks that had to go to stay within the limit
    /// (never the one just added).
    pub fn push(&mut self, chunk: Chunk) -> Vec<Chunk> {
        self.waiting_ms += chunk.duration_ms();
        self.waiting.push_back(chunk);
        let mut dropped = Vec::new();
        while self.waiting_ms > self.limit_ms && self.waiting.len() > 1 {
            if let Some(oldest) = self.waiting.pop_front() {
                self.waiting_ms -= oldest.duration_ms();
                dropped.push(oldest);
            }
        }
        dropped
    }

    pub fn pop(&mut self) -> Option<Chunk> {
        let chunk = self.waiting.pop_front()?;
        self.waiting_ms -= chunk.duration_ms();
        Some(chunk)
    }

    /// Everything still waiting, oldest first; the queue is left empty.
    pub fn take_all(&mut self) -> Vec<Chunk> {
        self.waiting_ms = 0;
        self.waiting.drain(..).collect()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn len(&self) -> usize {
        self.waiting.len()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn waiting_ms(&self) -> u64 {
        self.waiting_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUIET: f32 = 0.0005;
    const SPEECH: f32 = 0.05;

    /// A frame whose RMS is `level` (a square wave of that height).
    fn frame(level: f32) -> Vec<f32> {
        (0..FRAME_SAMPLES)
            .map(|index| if index % 2 == 0 { level } else { -level })
            .collect()
    }

    /// Push `count` frames of `level`, one after another from `*ms`.
    fn run(chunker: &mut Chunker, ms: &mut u64, count: usize, level: f32) -> Vec<Chunk> {
        let mut chunks = Vec::new();
        for _ in 0..count {
            chunks.extend(chunker.push(*ms, &frame(level)));
            *ms += FRAME_MS;
        }
        chunks
    }

    fn chunk_of(offset_ms: u64, frames: usize) -> Chunk {
        Chunk {
            track: Track::Me,
            offset_ms,
            samples: vec![0.0; frames * FRAME_SAMPLES],
            clear_ms: 0,
        }
    }

    #[test]
    fn a_second_of_silence_ends_the_chunk_with_pre_roll_and_a_short_tail() {
        let mut chunker = Chunker::new(Track::Them);
        let mut ms = 0;
        assert!(run(&mut chunker, &mut ms, 5, QUIET).is_empty());
        assert!(run(&mut chunker, &mut ms, 20, SPEECH).is_empty());
        // Nine silent frames are not yet a second.
        assert!(run(&mut chunker, &mut ms, 9, QUIET).is_empty());
        assert!(chunker.has_open_chunk());
        let chunks = run(&mut chunker, &mut ms, 1, QUIET);
        assert_eq!(chunks.len(), 1);
        let chunk = &chunks[0];
        assert_eq!(chunk.track, Track::Them);
        // 3 frames of pre-roll (200..500), 20 of speech, 3 of tail.
        assert_eq!(chunk.offset_ms, 200);
        assert_eq!(chunk.samples.len(), 26 * FRAME_SAMPLES);
        assert_eq!(chunk.duration_ms(), 2_600);
        assert_eq!(chunk.end_ms(), 2_800);
        assert_eq!(chunk.clear_ms, 2_000);
        assert!(!chunker.has_open_chunk());
        // The samples are the frames themselves, in order.
        assert_eq!(chunk.samples[0], QUIET);
        assert_eq!(chunk.samples[3 * FRAME_SAMPLES], SPEECH);
        assert_eq!(chunk.samples[23 * FRAME_SAMPLES], QUIET);
    }

    #[test]
    fn fifteen_seconds_is_cut_at_the_quietest_window_of_the_last_two() {
        let mut chunker = Chunker::new(Track::Me);
        let mut ms = 0;
        let mut chunks = run(&mut chunker, &mut ms, 137, SPEECH);
        // One dip, 1.3 s before the limit: still inside the last two seconds.
        chunks.extend(run(&mut chunker, &mut ms, 1, 0.01));
        chunks.extend(run(&mut chunker, &mut ms, 11, SPEECH));
        assert!(chunks.is_empty(), "149 frames are under the limit");
        chunks.extend(run(&mut chunker, &mut ms, 1, SPEECH));
        assert_eq!(chunks.len(), 1);
        let first = &chunks[0];
        assert_eq!(first.offset_ms, 0);
        assert_eq!(first.duration_ms(), 13_700);
        assert_eq!(first.clear_ms, 13_700);
        assert!(first.duration_ms() <= 15_000);
        let first_end_ms = first.end_ms();
        assert!(
            chunker.has_open_chunk(),
            "the rest carries on as the next chunk"
        );

        // The next chunk starts exactly at the cut, with the dip as its first frame.
        chunks.extend(run(&mut chunker, &mut ms, 50, SPEECH));
        let second = chunker.flush().expect("the open chunk");
        assert_eq!(second.offset_ms, 13_700);
        assert_eq!(second.offset_ms, first_end_ms);
        assert_eq!(second.duration_ms(), 6_300);
        assert_eq!(second.clear_ms, 6_200);
        assert_eq!(second.samples[0], 0.01);
        assert_eq!(second.samples[FRAME_SAMPLES], SPEECH);
    }

    #[test]
    fn unbroken_speech_is_cut_every_fifteen_seconds_without_losing_a_frame() {
        let mut chunker = Chunker::new(Track::Me);
        let mut ms = 0;
        let mut chunks = run(&mut chunker, &mut ms, 600, SPEECH);
        chunks.extend(chunker.flush());
        let total: u64 = chunks.iter().map(Chunk::duration_ms).sum();
        assert_eq!(total, 60_000);
        assert_eq!(chunks[0].offset_ms, 0);
        for pair in chunks.windows(2) {
            assert_eq!(pair[1].offset_ms, pair[0].end_ms());
            assert!(pair[0].duration_ms() <= 15_000);
            // With no dip the first of the last twenty windows is the cut: 13 s chunks.
            assert_eq!(pair[0].duration_ms(), 13_000);
        }
    }

    #[test]
    fn a_gap_in_meeting_time_ends_the_chunk() {
        let mut chunker = Chunker::new(Track::Me);
        let mut ms = 0;
        assert!(run(&mut chunker, &mut ms, 10, SPEECH).is_empty());
        // A pause: the next frame is four seconds later.
        ms = 5_000;
        let chunks = run(&mut chunker, &mut ms, 1, SPEECH);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].offset_ms, 0);
        assert_eq!(chunks[0].duration_ms(), 1_000);
        // The audio after the gap is its own chunk, at its own meeting time.
        assert!(run(&mut chunker, &mut ms, 4, SPEECH).is_empty());
        let after = chunker.flush().expect("the chunk after the gap");
        assert_eq!(after.offset_ms, 5_000);
        assert_eq!(after.duration_ms(), 500);
    }

    #[test]
    fn pre_roll_never_reaches_across_a_gap() {
        let mut chunker = Chunker::new(Track::Them);
        let mut ms = 0;
        assert!(run(&mut chunker, &mut ms, 3, QUIET).is_empty());
        ms = 60_000;
        assert!(run(&mut chunker, &mut ms, 2, SPEECH).is_empty());
        let chunk = chunker.flush().expect("speech after the gap");
        assert_eq!(chunk.offset_ms, 60_000);
        assert_eq!(chunk.duration_ms(), 200);
    }

    #[test]
    fn chunks_never_overlap_and_offsets_are_exact() {
        let mut chunker = Chunker::new(Track::Me);
        let mut ms = 700;
        let mut chunks = Vec::new();
        // Talk, a pause, talk that runs past fifteen seconds, a jump in meeting time, a
        // short word, a blip.
        for (count, level) in [
            (4, QUIET),
            (30, SPEECH),
            (15, QUIET),
            (8, SPEECH),
            (4, QUIET),
            (170, SPEECH),
            (12, QUIET),
        ] {
            chunks.extend(run(&mut chunker, &mut ms, count, level));
        }
        ms += 2_300;
        for (count, level) in [(3, SPEECH), (20, QUIET), (1, SPEECH), (20, QUIET)] {
            chunks.extend(run(&mut chunker, &mut ms, count, level));
        }
        chunks.extend(chunker.flush());
        assert_eq!(chunks.len(), 4);
        let offsets: Vec<u64> = chunks.iter().map(|chunk| chunk.offset_ms).collect();
        assert_eq!(offsets, vec![800, 5_300, 18_300, 27_300]);
        let lengths: Vec<u64> = chunks.iter().map(Chunk::duration_ms).collect();
        assert_eq!(lengths, vec![3_600, 13_000, 5_800, 600]);
        let clear: Vec<u64> = chunks.iter().map(|chunk| chunk.clear_ms).collect();
        assert_eq!(clear, vec![3_000, 12_300, 5_500, 300]);
        for pair in chunks.windows(2) {
            assert!(pair[1].offset_ms >= pair[0].end_ms(), "chunks overlap");
        }
        for chunk in &chunks {
            assert_eq!(chunk.offset_ms % FRAME_MS, 0);
            assert_eq!(chunk.samples.len() % FRAME_SAMPLES, 0);
            assert!(chunk.duration_ms() <= 15_000);
        }
        // The single 100 ms blip at 29.6 s was not worth a request.
        assert!(chunks.iter().all(|chunk| chunk.end_ms() < 29_000));
    }

    #[test]
    fn frames_that_start_before_audio_already_taken_are_dropped() {
        let mut chunker = Chunker::new(Track::Me);
        assert!(chunker.push(1_000, &frame(SPEECH)).is_empty());
        assert!(chunker.push(1_050, &frame(SPEECH)).is_empty());
        assert!(chunker.push(1_000, &frame(SPEECH)).is_empty());
        assert!(chunker.push(0, &frame(SPEECH)).is_empty());
        assert_eq!(chunker.dropped_overlapping(), 3);
        assert_eq!(chunker.audio_end_ms(), Some(1_100));
        assert!(chunker.push(1_100, &frame(SPEECH)).is_empty());
        let chunk = chunker.flush().expect("two frames of speech");
        assert_eq!(chunk.offset_ms, 1_000);
        assert_eq!(chunk.duration_ms(), 200);
        // A frame of the wrong size is not audio the chunker can place.
        assert!(chunker.push(1_200, &[0.5; 800]).is_empty());
        assert_eq!(chunker.dropped_misshapen(), 1);
        assert_eq!(chunker.audio_end_ms(), Some(1_200));
    }

    #[test]
    fn the_gate_follows_the_room_and_stays_within_its_limits() {
        // A silent room: the gate rests on its lower limit.
        let mut quiet_room = Chunker::new(Track::Me);
        let mut ms = 0;
        run(&mut quiet_room, &mut ms, 100, QUIET);
        assert_eq!(quiet_room.gate(), 0.0015);
        run(&mut quiet_room, &mut ms, 1, 0.005);
        assert!(
            quiet_room.has_open_chunk(),
            "0.005 is speech in a quiet room"
        );

        // A noisy room (a fan at 0.004): the gate rises to 1.5 times the noise.
        let mut noisy_room = Chunker::new(Track::Me);
        let mut noisy_ms = 0;
        run(&mut noisy_room, &mut noisy_ms, 100, 0.004);
        assert!(
            (noisy_room.gate() - 0.006).abs() < 1.0e-6,
            "{}",
            noisy_room.gate()
        );
        run(&mut noisy_room, &mut noisy_ms, 1, 0.005);
        assert!(
            !noisy_room.has_open_chunk(),
            "0.005 is the fan in a noisy room"
        );
        run(&mut noisy_room, &mut noisy_ms, 1, 0.05);
        assert!(noisy_room.has_open_chunk());

        // Nothing but loud audio: the gate stops at its upper limit, so speech still
        // opens a chunk from the very first frame.
        let mut loud = Chunker::new(Track::Them);
        let mut ms = 0;
        run(&mut loud, &mut ms, 50, 0.3);
        assert_eq!(loud.gate(), 0.02);
        assert!(loud.has_open_chunk());

        // The history is one minute: a minute of quiet forgets the fan.
        run(&mut noisy_room, &mut noisy_ms, 600, QUIET);
        assert_eq!(noisy_room.gate(), 0.0015);
    }

    #[test]
    fn faint_chunks_report_little_clear_audio() {
        let mut chunker = Chunker::new(Track::Them);
        let mut ms = 0;
        run(&mut chunker, &mut ms, 20, QUIET);
        // Over the gate (0.0015) but under twice the gate: heard, not clearly.
        run(&mut chunker, &mut ms, 10, 0.002);
        run(&mut chunker, &mut ms, 2, 0.004);
        let chunks = run(&mut chunker, &mut ms, 10, QUIET);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].clear_ms, 200);
        assert_eq!(chunks[0].duration_ms(), 1_800);
    }

    #[test]
    fn the_queue_drops_the_oldest_audio_past_three_minutes() {
        let mut queue = ChunkQueue::new(QUEUE_LIMIT_MS);
        for index in 0..12 {
            assert!(queue.push(chunk_of(index * 15_000, 150)).is_empty());
        }
        assert_eq!(queue.waiting_ms(), 180_000);
        // The thirteenth 15 s chunk pushes the first one out.
        let dropped = queue.push(chunk_of(180_000, 150));
        assert_eq!(dropped.len(), 1);
        assert_eq!(dropped[0].offset_ms, 0);
        assert_eq!(queue.len(), 12);
        assert_eq!(queue.waiting_ms(), 180_000);
        // Even a one-second chunk over the limit costs the oldest chunk.
        let dropped = queue.push(chunk_of(195_000, 10));
        assert_eq!(dropped.len(), 1);
        assert_eq!(dropped[0].offset_ms, 15_000);
        assert_eq!(queue.waiting_ms(), 166_000);

        assert_eq!(queue.pop().map(|chunk| chunk.offset_ms), Some(30_000));
        assert_eq!(queue.waiting_ms(), 151_000);
        let rest = queue.take_all();
        assert_eq!(rest.len(), 11);
        assert_eq!(rest[0].offset_ms, 45_000);
        assert!(queue.is_empty());
        assert_eq!(queue.waiting_ms(), 0);
        assert!(queue.pop().is_none());
    }

    #[test]
    fn a_chunk_longer_than_the_limit_is_kept_alone() {
        let mut queue = ChunkQueue::new(1_000);
        assert!(queue.push(chunk_of(0, 50)).is_empty());
        let dropped = queue.push(chunk_of(5_000, 50));
        assert_eq!(dropped.len(), 1);
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.pop().map(|chunk| chunk.offset_ms), Some(5_000));
    }
}
