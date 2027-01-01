//! Standalone Kokoro TTS via ort + misaki-rs (GPL-clean shipping backend).
//!
//! This is the SHIPPING TTS backend. It loads the Kokoro ONNX model directly
//! via the `ort` crate, with `misaki-rs` (default-features=false, no espeak)
//! for G2P phonemization. No sherpa-onnx dependency in this path.
//!
//! Measured: 0.24x realtime on Apple Silicon (CPU provider, release build).

use super::provider::{AudioOutput, PronunciationLexicon, TextToSpeech, TtsConfig};
use anyhow::{bail, Context};
use misaki_rs::{Language, G2P};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const SAMPLE_RATE: u32 = 24000;
const MAX_PHONEME_LENGTH: usize = 510;
/// A real `voices-v1.0.bin` has a few dozen entries of ~0.5 MiB each. The
/// file is downloaded, so bound what a hostile or corrupted archive can make
/// us decompress.
const MAX_NPZ_ENTRIES: usize = 1024;
const MAX_NPZ_ENTRY_BYTES: u64 = 16 * 1024 * 1024;
/// All entries together: the real file is about 27 MiB.
const MAX_NPZ_TOTAL_BYTES: u64 = 256 * 1024 * 1024;

/// Limits for [`VoiceStyles::load_npz_with_limits`]; tests use small ones.
#[derive(Clone, Copy)]
struct NpzLimits {
    entries: usize,
    entry_bytes: u64,
    total_bytes: u64,
}

const NPZ_LIMITS: NpzLimits = NpzLimits {
    entries: MAX_NPZ_ENTRIES,
    entry_bytes: MAX_NPZ_ENTRY_BYTES,
    total_bytes: MAX_NPZ_TOTAL_BYTES,
};

/// Read at most `limit` bytes. One byte past the limit is requested so a
/// stream that outgrows its declared size is rejected, not truncated.
fn read_to_end_capped(reader: &mut impl std::io::Read, limit: u64) -> anyhow::Result<Vec<u8>> {
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(reader, limit + 1), &mut buf)?;
    if buf.len() as u64 > limit {
        anyhow::bail!("exceeds {limit} bytes");
    }
    Ok(buf)
}

/// The Kokoro phoneme vocabulary: IPA character → token ID.
/// Extracted from kokoro-onnx Python DEFAULT_VOCAB (authoritative source).
fn build_vocab() -> HashMap<char, i64> {
    [
        (';', 1),
        (':', 2),
        (',', 3),
        ('.', 4),
        ('!', 5),
        ('?', 6),
        ('\u{2014}', 9),  // —
        ('\u{2026}', 10), // …
        ('"', 11),
        ('(', 12),
        (')', 13),
        ('\u{201C}', 14), // "
        ('\u{201D}', 15), // "
        (' ', 16),
        ('\u{0303}', 17), // ̃
        ('\u{02A3}', 18), // ʣ
        ('\u{02A5}', 19), // ʥ
        ('\u{02A6}', 20), // ʦ
        ('\u{02A8}', 21), // ʨ
        ('\u{1D5D}', 22), // ᵝ
        ('\u{AB67}', 23), // ꭧ
        ('A', 24),
        ('I', 25),
        ('O', 31),
        ('Q', 33),
        ('S', 35),
        ('T', 36),
        ('W', 39),
        ('Y', 41),
        ('\u{1D4A}', 42), // ᵊ
        ('a', 43),
        ('b', 44),
        ('c', 45),
        ('d', 46),
        ('e', 47),
        ('f', 48),
        ('h', 50),
        ('i', 51),
        ('j', 52),
        ('k', 53),
        ('l', 54),
        ('m', 55),
        ('n', 56),
        ('o', 57),
        ('p', 58),
        ('q', 59),
        ('r', 60),
        ('s', 61),
        ('t', 62),
        ('u', 63),
        ('v', 64),
        ('w', 65),
        ('x', 66),
        ('y', 67),
        ('z', 68),
        ('\u{0251}', 69),  // ɑ
        ('\u{0250}', 70),  // ɐ
        ('\u{0252}', 71),  // ɒ
        ('\u{00E6}', 72),  // æ
        ('\u{03B2}', 75),  // β
        ('\u{0254}', 76),  // ɔ
        ('\u{0255}', 77),  // ɕ
        ('\u{00E7}', 78),  // ç
        ('\u{0256}', 80),  // ɖ
        ('\u{00F0}', 81),  // ð
        ('\u{02A4}', 82),  // ʤ
        ('\u{0259}', 83),  // ə
        ('\u{025A}', 85),  // ɚ
        ('\u{025B}', 86),  // ɛ
        ('\u{025C}', 87),  // ɜ
        ('\u{025F}', 90),  // ɟ
        ('\u{0261}', 92),  // ɡ
        ('\u{0265}', 99),  // ɥ
        ('\u{0268}', 101), // ɨ
        ('\u{026A}', 102), // ɪ
        ('\u{029D}', 103), // ʝ
        ('\u{026F}', 110), // ɯ
        ('\u{0270}', 111), // ɰ
        ('\u{014B}', 112), // ŋ
        ('\u{0273}', 113), // ɳ
        ('\u{0272}', 114), // ɲ
        ('\u{0274}', 115), // ɴ
        ('\u{00F8}', 116), // ø
        ('\u{0278}', 118), // ɸ
        ('\u{03B8}', 119), // θ
        ('\u{0153}', 120), // œ
        ('\u{0279}', 123), // ɹ
        ('\u{027E}', 125), // ɾ
        ('\u{027B}', 126), // ɻ
        ('\u{0281}', 128), // ʁ
        ('\u{027D}', 129), // ɽ
        ('\u{0282}', 130), // ʂ
        ('\u{0283}', 131), // ʃ
        ('\u{0288}', 132), // ʈ
        ('\u{02A7}', 133), // ʧ
        ('\u{028A}', 135), // ʊ
        ('\u{028B}', 136), // ʋ
        ('\u{028C}', 138), // ʌ
        ('\u{0263}', 139), // ɣ
        ('\u{0264}', 140), // ɤ
        ('\u{03C7}', 142), // χ
        ('\u{028E}', 143), // ʎ
        ('\u{0292}', 147), // ʒ
        ('\u{0294}', 148), // ʔ
        ('\u{02C8}', 156), // ˈ
        ('\u{02CC}', 157), // ˌ
        ('\u{02D0}', 158), // ː
        ('\u{02B0}', 162), // ʰ
        ('\u{02B2}', 164), // ʲ
        ('\u{2193}', 169), // ↓
        ('\u{2192}', 171), // →
        ('\u{2197}', 172), // ↗
        ('\u{2198}', 173), // ↘
        ('\u{1D7B}', 177), // ᵻ
    ]
    .into_iter()
    .collect()
}

/// Split text into sentences for chunked TTS synthesis.
/// Splits on sentence-ending punctuation (.!?) followed by whitespace.
fn split_sentences(text: &str) -> Vec<String> {
    let mut sentences = Vec::new();
    let mut current = String::new();

    let mut chars = text.char_indices().peekable();
    while let Some((i, ch)) = chars.next() {
        current.push(ch);
        if (ch == '.' || ch == '!' || ch == '?') && current.len() > 5 {
            // A sentence boundary is punctuation followed by whitespace or the
            // end of the text. "robots.txt" and "24.5%" are not boundaries:
            // splitting there made the voice say "robots" and then, after a
            // pause, "txt".
            if chars.peek().is_none_or(|(_, next)| next.is_whitespace())
                && !(ch == '.' && crate::voice::speech_normalize::period_continues(text, i))
            {
                sentences.push(current.trim().to_string());
                current = String::new();
            }
        }
    }
    if !current.trim().is_empty() {
        sentences.push(current.trim().to_string());
    }
    if sentences.is_empty() {
        sentences.push(text.to_string());
    }
    sentences
}

fn phonemes_to_tokens(phonemes: &str, vocab: &HashMap<char, i64>) -> Vec<i64> {
    let mut tokens: Vec<i64> = Vec::new();
    tokens.push(0); // start pad
    for ch in phonemes.chars() {
        // Skip zero-width joiner (U+200D) inserted by misaki-rs in diphthongs
        if ch == '\u{200D}' {
            continue;
        }
        if let Some(&id) = vocab.get(&ch) {
            tokens.push(id);
        }
        // Skip chars not in vocab (matches Python behavior)
    }
    tokens.push(0); // end pad
    if tokens.len() > MAX_PHONEME_LENGTH + 2 {
        tokens.truncate(MAX_PHONEME_LENGTH + 2);
    }
    tokens
}

/// Built-in pronunciation overrides for technical terms misaki's G2P mishears.
///
/// Values are Kokoro IPA (the same alphabet `build_vocab` tokenizes); `ˈ`/`ˌ`
/// mark primary/secondary stress and `ː` marks length. Acronyms are spelled out
/// letter-by-letter so they aren't read as words ("API" → "appy", "URL" →
/// "earl"). Edit a value here to retune a term — no audio rebuild required.
fn technical_lexicon() -> PronunciationLexicon {
    PronunciationLexicon::from_pairs([
        // Product names — the headline fix: "Claude" must not become "Cloud".
        ("claude code", "klˈɔːd kˈəʊd"),
        ("claude", "klˈɔːd"),
        ("dropdown", "drˈɒpdaʊn"),
        // Coined product names — misaki/G2P spells these letter-by-letter or
        // mis-stresses them. Pronounce as words (#516).
        ("permagent", "pˈɜːməʤɛnt"),       // Per-ma-jent
        ("permagentd", "pˈɜːməʤɛnt dˈiː"), // the daemon: "Permagent-D"
        ("spectral", "spˈɛktrəl"),         // SPEK-truhl
        ("kinrows", "kˈɪnrəʊz"),           // KIN-rohz
        // ── Corrupt misaki dictionary entries ──
        // These words ARE in misaki's dictionary, so the OOV compound splitter
        // never sees them — they must be overridden by hand. Each value below
        // is the G2P output for the correct respelling.
        //
        // "coworking" ships as kˈaʊɜːkɪŋ — the vowel of COW and no /w/ at all,
        // i.e. "cow-erking". Its parts are both right (co → kˈəʊ,
        // working → wˈɜːkɪŋ), which is exactly the respelling fix.
        ("coworking", "kˈəʊwˈɜːkɪŋ"),
        ("coworkings", "kˈəʊwˈɜːkɪŋz"),
        ("co-working", "kˈəʊwˈɜːkɪŋ"),
        // "repo" ships as ɹˈiːpQ — a literal capital Q, which is not a phoneme.
        ("repo", "ɹˈiːpəʊ"),
        ("repos", "ɹˈiːpəʊz"),
        // ── Seeds: OOV with no safe compound split ──
        // Verified against the gb dictionaries: none of these decompose, so
        // without an entry each is spelled out letter by letter.
        ("sqlite", "ˌɛskjuːˌɛlˈaɪt"), // "S-Q-L-ite", how it is said aloud
        ("xterm", "ˈɛkstɜːm"),        // "ex-term"
        ("kubernetes", "kˌuːbənˈɛtiːz"),
        ("agritech", "ˈaɡrɪtɛk"),
        ("kuzu", "kˈuːzuː"),
        ("neon", "nˈiːɒn"),
        ("proptech", "prˈɒptɛk"), // resolves by split too; pinned for demos
        // Story names (2026-08-21 iPhone): misaki spells these letter-by-letter
        // and save_pronunciation refused "peth"/"taran" as invented syllables.
        ("elspeth", "ˈɛlspɛθ"),
        ("princess elspeth", "prˈɪnsɛs ˈɛlspɛθ"),
        ("taran", "tˈærən"),
        ("taran the pigkeeper", "tˈærən ðə pˈɪɡkiːpə"),
        ("pigkeeper", "pˈɪɡkiːpə"),
        ("barty", "bˈɑːti"),
        ("barty the troll", "bˈɑːti ðə tɹˈɒl"),
        ("prydain", "prˈɪdaɪn"),
        ("prideine", "prˈɪdaɪn"),
        ("kingdom of prydain", "kˈɪŋdəm əv prˈɪdaɪn"),
        ("kingdom of prideine", "kˈɪŋdəm əv prˈɪdaɪn"),
        // Contractions: ASCII keys. Curly apostrophes are folded before lookup.
        ("should've", "ʃˈʊdəv"),
        ("would've", "wˈʊdəv"),
        ("could've", "kˈʊdəv"),
        ("might've", "mˈaɪtəv"),
        ("must've", "mˈʌstəv"),
        // Acronyms, spelled out letter-by-letter.
        ("api", "ˌeɪpˌiːˈaɪ"),
        ("url", "jˌuːˌɑːrˈɛl"),
        ("cli", "sˌiːˌɛlˈaɪ"),
        ("uuid", "jˌuːjˌuːˌaɪdˈiː"),
        // Exact unresolved tokens from the 2026-08-28 iPhone transcript.
        // Without these misaki spells each one aloud letter by letter; the
        // logs showed `gpt`, `seo`, and colloquial `doin` reaching that path.
        ("gpt", "ʤˌiːpˌiːtˈiː"),
        ("chatgpt", "tʃˈæt ʤˌiːpˌiːtˈiː"),
        ("seo", "ˌɛsˌiːˈəʊ"),
        ("usa", "jˌuːˌɛsˈeɪ"),
        ("doin", "dˈuːɪŋ"),
        ("doin'", "dˈuːɪŋ"),
        // V-09 (2026-10-14): tool, provider and model names Henry says
        // himself. "Tavily" halted a live answer to ask how to say it. With
        // no live teaching (D5) an unseeded name still gets a best-guess
        // reading, but the names he says most should be right, not guessed.
        ("tavily", "tˈævɪli"),
        ("deepseek", "dˈiːpsiːk"),
        ("minimax", "mˈɪnimæks"),
        ("ollama", "əlˈɑːmə"),
        ("qwen", "kwˈɛn"),
        ("kokoro", "kəkˈɔːrəʊ"),
        ("minicpm", "mˈɪni sˌiːpˌiːˈɛm"),
        ("openrouter", "ˈəʊpən rˈuːtə"),
    ])
    .with_pairs(crate::voice::pronunciations::lexicon_pairs())
}

/// Combine the built-in technical pronunciations with per-call user entries.
/// User pronunciations win for matching keys without hiding unrelated seeds.
fn effective_lexicon(
    seeded: &PronunciationLexicon,
    user: Option<&PronunciationLexicon>,
) -> PronunciationLexicon {
    let mut effective = seeded.clone();
    if let Some(user) = user {
        effective.entries.extend(user.entries.clone());
    }
    effective
}

/// A planned phoneme segment: either a verbatim override pulled from the
/// lexicon, or raw text still to be run through misaki G2P.
#[derive(Debug, PartialEq, Eq)]
enum Segment {
    /// Override phonemes (already in IPA), used verbatim.
    Override(String),
    /// Source text to be phonemized by G2P.
    Text(String),
}

/// A refused syllable should name a swap that would save, not just the reject.
/// Last night the user tried `speth` / `ayn` eight times and got no alternative.
fn suggest_respell_part(part: &str) -> Option<&'static str> {
    Some(match part.trim().to_ascii_lowercase().as_str() {
        "jent" => "'gent'",
        "per" => "'purr'",
        "speth" | "peth" => "'seth' or 'else peth'",
        "ayn" => "'ine' or 'in'",
        "prid" => "'pride'",
        _ => return None,
    })
}

/// Lowercase a token with leading/trailing ASCII punctuation stripped, for
/// case- and punctuation-insensitive lexicon matching.
fn match_key(token: &str) -> String {
    crate::voice::speech_normalize::fold_apostrophes(token)
        .trim_matches(|c: char| c.is_ascii_punctuation())
        .to_lowercase()
}

/// Split `sentence` into segments, replacing whole-word (and multi-word) lexicon
/// hits with `Override` phonemes and leaving everything else as `Text` for G2P.
/// Greedy longest-phrase match so "claude code" wins over "claude".
///
/// Pure (no G2P) so it can be unit-tested without the model. When the sentence
/// contains no lexicon term the result is a single `Text` segment — the caller's
/// common path stays byte-identical to plain G2P.
fn plan_segments(sentence: &str, lexicon: &PronunciationLexicon) -> Vec<Segment> {
    let words: Vec<&str> = sentence.split_whitespace().collect();
    let max_phrase = lexicon.max_phrase_words().max(1);

    let mut segments: Vec<Segment> = Vec::new();
    let mut pending: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        // Try the longest phrase first, down to a single word.
        let mut matched: Option<(usize, String)> = None;
        let upper = max_phrase.min(words.len() - i);
        for len in (1..=upper).rev() {
            let key = words[i..i + len]
                .iter()
                .map(|w| match_key(w))
                .collect::<Vec<_>>()
                .join(" ");
            if let Some(phonemes) = lexicon.get(&key) {
                matched = Some((len, phonemes.to_string()));
                break;
            }
        }
        if let Some((len, phonemes)) = matched {
            if !pending.is_empty() {
                segments.push(Segment::Text(pending.join(" ")));
                pending.clear();
            }
            // Preserve any trailing punctuation on the last matched word so
            // sentence-final pauses survive ("...Claude Code." keeps the ".").
            let last = words[i + len - 1];
            let trailing: String = last
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_punctuation())
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            segments.push(Segment::Override(format!("{phonemes}{trailing}")));
            i += len;
        } else {
            pending.push(words[i]);
            i += 1;
        }
    }
    if !pending.is_empty() {
        segments.push(Segment::Text(pending.join(" ")));
    }
    segments
}

/// misaki's own dictionaries, as the compound splitter's oracle. `Lexicon`
/// exposes `golds`/`silvers` publicly, so this borrows the already-loaded maps
/// — no second copy of 390k entries.
struct MisakiDict<'a>(&'a G2P);

impl crate::voice::compound::WordDict for MisakiDict<'_> {
    fn in_gold(&self, word: &str) -> bool {
        self.0.lexicon.golds.contains_key(word)
    }
    fn known(&self, word: &str) -> bool {
        // is_known() also covers misaki's own casing/symbol special cases, so a
        // word it can already handle is never needlessly split.
        self.0.lexicon.golds.contains_key(word)
            || self.0.lexicon.silvers.contains_key(word)
            || self.0.lexicon.is_known(word, "")
    }
}

/// Phonemize `sentence` to a single IPA string, consulting `lexicon` for
/// overrides before falling back to misaki G2P for the rest.
///
/// Out-of-vocabulary compounds are decomposed BEFORE G2P (see voice::compound):
/// without its espeak fallback misaki spells unknown words letter by letter, so
/// "proptech" arrived as "P-R-O-P-T-E-C-H". Rewriting the text — rather than
/// splicing phonemes together by hand — keeps misaki's tagging and stress
/// assignment in charge of the result.
///
/// Words that survive as unresolved are returned so the caller can log what
/// speech is still guessing at, instead of that only surfacing mid-demo.
fn phonemize(
    g2p: &G2P,
    sentence: &str,
    lexicon: &PronunciationLexicon,
) -> anyhow::Result<(String, Vec<String>)> {
    let sentence = crate::voice::speech_normalize::fold_apostrophes(sentence);
    let sentence = crate::voice::pronunciations::speak_numbers(&sentence);
    let mut out = String::new();
    let mut unresolved: Vec<String> = Vec::new();
    for seg in plan_segments(&sentence, lexicon) {
        // misaki already ends a segment with a space: join only when needed,
        // so plain text stays byte-identical to the base output.
        if !out.is_empty() && !out.ends_with(char::is_whitespace) {
            out.push(' ');
        }
        match seg {
            // A lexicon hit is authoritative — never second-guess a taught word.
            Segment::Override(p) => out.push_str(&p),
            Segment::Text(t) => {
                let (expanded, mut oov) =
                    crate::voice::compound::expand_compounds(&MisakiDict(g2p), &t);
                unresolved.append(&mut oov);
                let (phonemes, _tokens) = g2p.g2p(&expanded)?;
                out.push_str(&phonemes);
            }
        }
    }
    Ok((out, unresolved))
}

/// One unknown word the synthesizer substituted (D5: substitute, never refuse).
#[derive(Debug, Clone, PartialEq, Eq)]
struct PlannedSubstitution {
    /// Lowercased key as G2P reported it.
    word: String,
    /// As written in the sentence, for the review list.
    display: String,
    /// Best-guess reading, or `None` when nothing voiceable existed and the
    /// word itself was left out (the rest of the sentence is still spoken).
    ipa: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SubstitutionPlan {
    /// Text to re-phonemize: compound-expanded, unvoiceable words removed.
    text: String,
    /// Fallback readings keyed by lowercased word.
    overlay: Vec<(String, String)>,
    subs: Vec<PlannedSubstitution>,
}

/// Pure: decide how each unresolved word is spoken instead of letter-spelled.
///
/// `original` is the sentence as written (for display form and acronym
/// detection), `expanded` the same sentence after compound expansion, so a
/// part of `gpt-upneen` or `OpenUpneen` is its own whitespace token and the
/// overlay can match it whole. Short ALL-CAPS tokens are acronyms: spelling
/// them IS the right reading, so they are neither substituted nor queued.
fn plan_substitution(original: &str, expanded: &str, unresolved: &[String]) -> SubstitutionPlan {
    let mut subs: Vec<PlannedSubstitution> = Vec::new();
    for word in unresolved {
        let key = word.trim().to_lowercase();
        if key.is_empty() || subs.iter().any(|s| s.word == key) {
            continue;
        }
        let display = original
            .split(|c: char| !(c.is_alphanumeric() || c == '\''))
            .find(|t| t.eq_ignore_ascii_case(&key))
            .unwrap_or(&key)
            .to_string();
        if crate::voice::oov_fallback::is_spelled_acronym(&display) {
            continue;
        }
        subs.push(PlannedSubstitution {
            ipa: crate::voice::oov_fallback::fallback_ipa(&key),
            word: key,
            display,
        });
    }
    let dropped: Vec<&str> = subs
        .iter()
        .filter(|s| s.ipa.is_none())
        .map(|s| s.word.as_str())
        .collect();
    let mut kept: Vec<String> = Vec::new();
    for token in expanded.split_whitespace() {
        if dropped.contains(&match_key(token).as_str()) {
            // Keep a sentence-final mark so the prosody still closes.
            let trailing: String = token
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_punctuation())
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            if !trailing.is_empty() {
                match kept.last_mut() {
                    Some(prev) => prev.push_str(&trailing),
                    None => kept.push(trailing),
                }
            }
            continue;
        }
        kept.push(token.to_string());
    }
    let overlay = subs
        .iter()
        .filter_map(|s| s.ipa.clone().map(|ipa| (s.word.clone(), ipa)))
        .collect();
    SubstitutionPlan {
        text: kept.join(" "),
        overlay,
        subs,
    }
}

/// [`phonemize`], but an unresolved word is replaced by its best-guess
/// reading (or left out when it has none) instead of being spelled letter by
/// letter. Returns the substitutions made so the caller can log and queue
/// them. A sentence with no unknown word takes exactly the old path.
fn phonemize_with_substitution(
    g2p: &G2P,
    sentence: &str,
    lexicon: &PronunciationLexicon,
) -> anyhow::Result<(String, Vec<PlannedSubstitution>)> {
    let (phonemes, unresolved) = phonemize(g2p, sentence, lexicon)?;
    if unresolved.is_empty() {
        return Ok((phonemes, Vec::new()));
    }
    let folded = crate::voice::speech_normalize::fold_apostrophes(sentence);
    let (expanded, _) = crate::voice::compound::expand_compounds(&MisakiDict(g2p), &folded);
    let plan = plan_substitution(&folded, &expanded, &unresolved);
    if plan.subs.is_empty() {
        // Only acronyms: misaki's letter-by-letter reading is correct.
        return Ok((phonemes, Vec::new()));
    }
    let mut effective = lexicon.clone();
    effective.entries.extend(plan.overlay.iter().cloned());
    let (substituted, still) = phonemize(g2p, &plan.text, &effective)?;
    if !still.is_empty() {
        tracing::debug!(
            target: "permagentd::voice",
            event = "voice_oov_unsubstituted",
            remaining = still.len(),
            "some unknown parts kept the default reading"
        );
    }
    Ok((substituted, plan.subs))
}

/// Voice style vectors loaded from voices-v1.0.bin (NPZ format).
struct VoiceStyles {
    /// voice_name → style tensor [510, 1, 256]
    styles: HashMap<String, Vec<f32>>,
    style_dim: usize,
}

impl VoiceStyles {
    fn load(path: &Path) -> anyhow::Result<Self> {
        // The voices file is a raw f32 binary with a known layout per voice.
        // For the kokoro-onnx NPZ format, we'd use npyz. But the sherpa-onnx
        // voices.bin is raw floats. We support both by trying NPZ first.
        //
        // For the shipping path, we use the kokoro-onnx voices-v1.0.bin (NPZ).
        // This is downloaded separately from the sherpa-onnx model files.
        //
        // Fallback: if the file can't be parsed as NPZ, treat it as a single
        // flat f32 array for a default voice.
        let data = std::fs::read(path).context("Failed to read voices file")?;

        // NPZ files start with PK (zip magic bytes)
        if data.len() >= 2 && data[0] == 0x50 && data[1] == 0x4B {
            Self::load_npz(path)
        } else {
            // Raw f32 binary — treat as single default voice
            let floats: Vec<f32> = data
                .chunks_exact(4)
                .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect();
            let mut styles = HashMap::new();
            styles.insert("default".to_string(), floats);
            Ok(Self {
                styles,
                style_dim: 256,
            })
        }
    }

    fn load_npz(path: &Path) -> anyhow::Result<Self> {
        Self::load_npz_with_limits(path, NPZ_LIMITS)
    }

    fn load_npz_with_limits(path: &Path, limits: NpzLimits) -> anyhow::Result<Self> {
        // NPZ is a zip of .npy files. Each .npy has a header + raw data.
        let file = std::fs::File::open(path)?;
        let mut archive = zip::ZipArchive::new(file).context("Failed to open voices NPZ")?;

        if archive.has_duplicate_names() {
            anyhow::bail!("voices NPZ has duplicate entry names");
        }
        if archive.len() > limits.entries {
            anyhow::bail!("voices NPZ has too many entries ({})", archive.len());
        }

        let mut styles = HashMap::new();
        let mut total_read: u64 = 0;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i)?;
            let name = String::from_utf8_lossy(entry.name_raw())
                .trim_end_matches(".npy")
                .to_string();

            // Read .npy: skip header, read f32 data. The cap is enforced on
            // the bytes actually decompressed, not the size the archive claims.
            if entry.size() > limits.entry_bytes {
                anyhow::bail!(
                    "voices NPZ entry '{name}' is too large ({} bytes)",
                    entry.size()
                );
            }
            // What is left of the total budget also bounds this read.
            let budget = limits.total_bytes.saturating_sub(total_read);
            let buf = read_to_end_capped(&mut entry, limits.entry_bytes.min(budget)).with_context(
                || {
                    format!(
                        "voices NPZ entry '{name}' (entry limit {}, total limit {})",
                        limits.entry_bytes, limits.total_bytes
                    )
                },
            )?;
            total_read += buf.len() as u64;

            // Parse minimal .npy header: magic \x93NUMPY + version + header_len
            if buf.len() < 10 || &buf[0..6] != b"\x93NUMPY" {
                continue;
            }
            let header_len = u16::from_le_bytes([buf[8], buf[9]]) as usize;
            let data_start = 10 + header_len;
            if data_start >= buf.len() {
                continue;
            }

            let floats: Vec<f32> = buf[data_start..]
                .chunks_exact(4)
                .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect();
            styles.insert(name, floats);
        }

        Ok(Self {
            styles,
            style_dim: 256,
        })
    }

    /// Get the style vector for a voice at a given style index.
    /// NPZ shape: [510, 1, 256] flattened → index by style_index * 256.
    fn get_style(&self, voice: &str, style_index: usize) -> anyhow::Result<Vec<f32>> {
        let data = self
            .styles
            .get(voice)
            .ok_or_else(|| anyhow::anyhow!("Voice '{}' not found", voice))?;

        let offset = style_index * self.style_dim;
        if offset + self.style_dim > data.len() {
            bail!(
                "Style vector out of range: voice={}, style_index={}, offset={}, data_len={}, style_dim={}",
                voice, style_index, offset, data.len(), self.style_dim
            );
        }
        Ok(data[offset..offset + self.style_dim].to_vec())
    }

    fn voice_names(&self) -> Vec<&str> {
        self.styles.keys().map(|s| s.as_str()).collect()
    }
}

/// Standalone Kokoro TTS backend: ort + misaki-rs, GPL-clean.
///
/// The ONNX session requires `&mut self` for `run()`, so we wrap it in a Mutex.
/// Model is loaded ONCE at startup and reused across utterances.
pub struct OrtKokoroTts {
    session: Mutex<ort::session::Session>,
    g2p: Mutex<G2P>,
    vocab: HashMap<char, i64>,
    voices: VoiceStyles,
    default_voice: String,
    /// Built-in technical-term pronunciation overrides, consulted before G2P
    /// unless a per-call `TtsConfig.lexicon` is supplied.
    lexicon: PronunciationLexicon,
}

/// The ONNX execution provider for Kokoro.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KokoroProvider {
    Cpu,
    /// Apple CoreML (needs the `kokoro-coreml` build feature). Measured against
    /// the CPU provider with the `#[ignore]`d `kokoro_rtf_bench`; CPU stays the
    /// default until that shows a win on the owner's machine.
    CoreMl,
}

impl KokoroProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::CoreMl => "CoreML",
        }
    }
}

/// Session setup knobs. `from_env` is for experiments
/// (`PERMAGENT_KOKORO_PROVIDER=cpu|coreml`, `PERMAGENT_KOKORO_THREADS=<n>`);
/// the defaults are the shipped ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KokoroSessionOptions {
    pub provider: KokoroProvider,
    pub intra_threads: usize,
    pub inter_threads: usize,
}

impl Default for KokoroSessionOptions {
    fn default() -> Self {
        Self {
            provider: KokoroProvider::Cpu,
            intra_threads: 4,
            inter_threads: 4,
        }
    }
}

impl KokoroSessionOptions {
    pub fn from_env() -> Self {
        Self::from_values(
            std::env::var("PERMAGENT_KOKORO_PROVIDER").ok().as_deref(),
            std::env::var("PERMAGENT_KOKORO_THREADS").ok().as_deref(),
        )
    }

    /// Parse the two experiment values; anything unrecognized keeps the default.
    pub fn from_values(provider: Option<&str>, threads: Option<&str>) -> Self {
        let mut options = Self::default();
        if let Some(p) = provider {
            if p.trim().eq_ignore_ascii_case("coreml") {
                options.provider = KokoroProvider::CoreMl;
            }
        }
        if let Some(n) = threads.and_then(|t| t.trim().parse::<usize>().ok()) {
            if (1..=16).contains(&n) {
                options.intra_threads = n;
            }
        }
        options
    }
}

fn build_session(
    model_path: &Path,
    options: KokoroSessionOptions,
) -> anyhow::Result<ort::session::Session> {
    let mut builder = ort::session::Session::builder()
        .map_err(|e| anyhow::anyhow!("ort session builder: {}", e))?
        .with_inter_threads(options.inter_threads)
        .map_err(|e| anyhow::anyhow!("ort inter_threads: {}", e))?
        .with_intra_threads(options.intra_threads)
        .map_err(|e| anyhow::anyhow!("ort intra_threads: {}", e))?;
    match options.provider {
        KokoroProvider::Cpu => {}
        #[cfg(feature = "kokoro-coreml")]
        KokoroProvider::CoreMl => {
            builder = builder
                .with_execution_providers([ort::ep::CoreML::default().build()])
                .map_err(|e| anyhow::anyhow!("ort coreml provider: {}", e))?;
        }
        #[cfg(not(feature = "kokoro-coreml"))]
        KokoroProvider::CoreMl => {
            anyhow::bail!("CoreML needs a build with the `kokoro-coreml` feature");
        }
    }
    builder
        .commit_from_file(model_path)
        .map_err(|e| anyhow::anyhow!("ort load model: {}", e))
}

impl OrtKokoroTts {
    pub fn new(model_path: &Path, voices_path: &Path, default_voice: &str) -> anyhow::Result<Self> {
        Self::with_options(
            model_path,
            voices_path,
            default_voice,
            KokoroSessionOptions::from_env(),
        )
    }

    /// Build the ONNX session for `options`. A provider that cannot be set up
    /// (CoreML not compiled in, or refused by the runtime) falls back to the CPU
    /// provider rather than leaving the owner without a voice.
    pub fn with_options(
        model_path: &Path,
        voices_path: &Path,
        default_voice: &str,
        options: KokoroSessionOptions,
    ) -> anyhow::Result<Self> {
        let (session, provider_used) = match build_session(model_path, options) {
            Ok(built) => (built, options.provider),
            Err(error) if options.provider != KokoroProvider::Cpu => {
                tracing::warn!(
                    target: "permagentd::voice",
                    provider = options.provider.as_str(),
                    error = %error,
                    "Kokoro provider unavailable; falling back to CPU"
                );
                let cpu = KokoroSessionOptions {
                    provider: KokoroProvider::Cpu,
                    ..options
                };
                (build_session(model_path, cpu)?, KokoroProvider::Cpu)
            }
            Err(error) => return Err(error),
        };

        let g2p = G2P::new(Language::EnglishGB);

        let voices = VoiceStyles::load(voices_path).context("Failed to load voice styles")?;

        tracing::info!(
            target: "permagentd::voice",
            "OrtKokoroTts: loaded model, {} voices, default={}, threads=inter:{}/intra:{}, provider={}",
            voices.voice_names().len(),
            default_voice,
            options.inter_threads,
            options.intra_threads,
            provider_used.as_str()
        );

        // 0b: fail LOUD if a repacked voices-v1.0.bin is missing the keys the
        // product depends on (the default voice + the seeded British female).
        // A silently-thinned pack would otherwise surface as a runtime "voice
        // not found" deep in the picker — assert it up front instead.
        let names: Vec<&str> = voices.voice_names();
        for required in [default_voice, "bf_emma"] {
            if !names.contains(&required) {
                tracing::error!(
                    target: "permagentd::voice",
                    "VOICE PACK INTEGRITY: required voice '{}' missing from voices-v1.0.bin ({} voices present) — \
                     the pack is incomplete or repacked; voice selection/preview will be degraded",
                    required,
                    names.len()
                );
            }
        }

        Ok(Self {
            session: Mutex::new(session),
            g2p: Mutex::new(g2p),
            vocab: build_vocab(),
            voices,
            default_voice: default_voice.to_string(),
            lexicon: technical_lexicon(),
        })
    }
}

impl TextToSpeech for OrtKokoroTts {
    fn synthesize(&self, text: &str, config: &TtsConfig) -> anyhow::Result<AudioOutput> {
        // Split text into sentences and synthesize each separately.
        // Kokoro inference time scales superlinearly with token count —
        // 300 tokens takes ~25s vs 116 tokens at ~2s. Chunking keeps
        // each piece in the fast (<2s) regime.
        let sentences = split_sentences(text);
        tracing::debug!(
            target: "permagentd::voice",
            "TTS: text_len={} sentences={}",
            text.len(),
            sentences.len()
        );

        let mut all_samples: Vec<f32> = Vec::new();
        let voice_name = config.voice_id.as_deref().unwrap_or(&self.default_voice);
        let lexicon = effective_lexicon(&self.lexicon, config.lexicon.as_ref());

        for (i, sentence) in sentences.iter().enumerate() {
            if sentence.trim().is_empty() {
                continue;
            }

            let chunk_start = std::time::Instant::now();

            // G2P (lexicon overrides consulted before misaki for each word)
            let t_g2p = std::time::Instant::now();
            let (phonemes, substitutions) = {
                let g2p = self
                    .g2p
                    .lock()
                    .map_err(|e| anyhow::anyhow!("G2P lock: {}", e))?;
                phonemize_with_substitution(&g2p, sentence, &lexicon)?
            };
            // D5 (2026-10-14): an unknown word is never a reason to refuse
            // the sentence. It was substituted with a best-guess reading
            // above; log it and queue it for review (only inside a reply
            // scope, and never a word from the user's own transcript).
            if !substitutions.is_empty() {
                let subs: Vec<crate::voice::oov_log::Substitution<'_>> = substitutions
                    .iter()
                    .map(|s| crate::voice::oov_log::Substitution {
                        word: &s.word,
                        display: &s.display,
                        substitute_ipa: s.ipa.as_deref(),
                    })
                    .collect();
                crate::voice::oov_log::record_substitutions(sentence, &subs);
            }
            let g2p_ms = t_g2p.elapsed().as_millis();

            // Tokenize
            let t_tok = std::time::Instant::now();
            let tokens = phonemes_to_tokens(&phonemes, &self.vocab);
            // Captured before `tokens` is moved into the input tensor below —
            // the log used to hardcode 0 for this, so every chunk reported
            // "0 tokens" and the phoneme count was useless exactly where it
            // would diagnose a G2P failure.
            let token_count = tokens.len();
            let style_index = (tokens.len().saturating_sub(2)).min(509);
            let tok_ms = t_tok.elapsed().as_millis();

            // Style vector
            let t_style = std::time::Instant::now();
            let style = self.voices.get_style(voice_name, style_index)?;
            let style_ms = t_style.elapsed().as_millis();

            // ONNX inference
            use ort::value::Tensor;
            let t_tensor = std::time::Instant::now();
            let token_val = Tensor::from_array(([1usize, tokens.len()], tokens))
                .map_err(|e| anyhow::anyhow!("ort token tensor: {}", e))?;
            let style_val = Tensor::from_array(([1usize, style.len()], style))
                .map_err(|e| anyhow::anyhow!("ort style tensor: {}", e))?;
            let speed_val = Tensor::from_array(([1usize], vec![config.speed]))
                .map_err(|e| anyhow::anyhow!("ort speed tensor: {}", e))?;
            let tensor_ms = t_tensor.elapsed().as_millis();

            let t_lock = std::time::Instant::now();
            let mut session = self
                .session
                .lock()
                .map_err(|e| anyhow::anyhow!("Session lock: {}", e))?;
            let lock_ms = t_lock.elapsed().as_millis();

            let t_run = std::time::Instant::now();
            let outputs = session
                .run(ort::inputs![
                    "tokens" => token_val,
                    "style" => style_val,
                    "speed" => speed_val,
                ])
                .map_err(|e| anyhow::anyhow!("ort run: {}", e))?;
            let run_ms = t_run.elapsed().as_millis();

            let t_extract = std::time::Instant::now();
            let (_shape, raw_data) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|e| anyhow::anyhow!("extract tensor: {}", e))?;
            let chunk_samples: Vec<f32> = raw_data.to_vec();
            let extract_ms = t_extract.elapsed().as_millis();

            let chunk_ms = chunk_start.elapsed().as_millis();
            let chunk_dur = chunk_samples.len() as f32 / SAMPLE_RATE as f32;
            let rtf = chunk_ms as f32 / 1000.0 / chunk_dur.max(0.01);
            tracing::info!(
                target: "permagentd::voice",
                "TTS chunk {}/{}: {}ms ({:.1}s audio, {:.2}x RTF) | \
                 g2p={}ms tok={}ms style={}ms tensor={}ms lock={}ms RUN={}ms extract={}ms | \
                 {} tokens \"{}\"",
                i + 1, sentences.len(), chunk_ms, chunk_dur, rtf,
                g2p_ms, tok_ms, style_ms, tensor_ms, lock_ms, run_ms, extract_ms,
                token_count,
                &sentence.chars().take(40).collect::<String>()
            );

            all_samples.extend_from_slice(&chunk_samples);
        }

        Ok(AudioOutput {
            samples: all_samples,
            sample_rate: SAMPLE_RATE,
        })
    }

    fn sample_rate(&self) -> u32 {
        SAMPLE_RATE
    }

    fn list_voices(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .voices
            .voice_names()
            .iter()
            .map(|s| s.to_string())
            .collect();
        names.sort();
        names
    }

    /// Derive phonemes for a respelling, using the SAME G2P that speaks.
    ///
    /// Deliberately runs with an EMPTY lexicon: the point is to convert a
    /// respelling from first principles, and consulting the user lexicon here
    /// would let a previous (possibly wrong) entry for the same word feed back
    /// into its own replacement. Compound expansion still applies, so a
    /// respelling may itself contain an OOV compound.
    fn phonemize_text(&self, text: &str) -> anyhow::Result<String> {
        let g2p = self
            .g2p
            .lock()
            .map_err(|e| anyhow::anyhow!("G2P lock: {}", e))?;
        // Hyphens are how people respell names ("EL-speth"). The schema used
        // to forbid them; they are spaces to G2P. Name syllables (peth, taran)
        // overlay so a save is not refused for a real name.
        let text = crate::voice::speech_normalize::fold_apostrophes(text).replace('-', " ");
        let mut overlay = PronunciationLexicon::default();
        for part in text.split_whitespace() {
            let key = part
                .trim_matches(|c: char| c.is_ascii_punctuation())
                .to_ascii_lowercase();
            if let Some(ipa) = crate::voice::name_syllables::ipa_for(&key) {
                overlay.entries.insert(key, ipa.to_string());
            }
        }
        let (phonemes, unresolved) = phonemize(&g2p, &text, &overlay)?;
        let phonemes = phonemes.trim().to_string();
        if phonemes.is_empty() {
            anyhow::bail!("'{text}' produced no phonemes — try a different respelling");
        }
        // A respelling is only as good as its parts being REAL words. Anything
        // unresolved here will be spelled letter by letter, so accepting it
        // would store exactly the defect this path exists to prevent: teaching
        // "permagent" as "per ma jent" yielded "per mah JAY-EE-EN-TEE", and the
        // save reported success. Reject with the offending part named, so the
        // caller can pick a real word ("gent" for "jent") and try again.
        if !unresolved.is_empty() {
            let hints: Vec<String> = unresolved
                .iter()
                .filter_map(|part| suggest_respell_part(part).map(|s| format!("'{part}' → {s}")))
                .collect();
            let hint = if hints.is_empty() {
                "Respell using REAL English words — e.g. 'gent' not 'jent', \
                 'purr' not 'per' — each of which is spoken as written"
                    .to_string()
            } else {
                format!("Try {}.", hints.join("; "))
            };
            anyhow::bail!(
                "the respelling '{text}' contains {} that speech cannot pronounce and would \
                 spell out letter by letter: {}. {hint}",
                if unresolved.len() == 1 {
                    "a part"
                } else {
                    "parts"
                },
                unresolved.join(", ")
            );
        }
        // The unknown marker means misaki could not phonemize part of the
        // respelling; storing it would bake a "❓" into speech.
        if phonemes.contains(&g2p.unk) {
            anyhow::bail!(
                "'{text}' could not be pronounced — respell it using ordinary English words \
                 or syllables, e.g. 'prop tech' or 'per ma jent'"
            );
        }
        Ok(phonemes)
    }

    fn unresolved_words(&self, text: &str) -> Vec<String> {
        let Ok(g2p) = self.g2p.lock() else {
            return Vec::new();
        };
        // User overlay must win here too — a taught word is not unknown.
        let lex = effective_lexicon(
            &self.lexicon,
            crate::voice::user_lexicon::current().as_ref(),
        );
        phonemize(&g2p, text, &lex)
            .map(|(_, unresolved)| unresolved)
            .unwrap_or_default()
    }
}

/// Model paths for the standalone Kokoro TTS backend.
pub struct OrtKokoroModelPaths {
    pub model_path: PathBuf,
    pub voices_path: PathBuf,
}

impl OrtKokoroModelPaths {
    pub fn default_paths() -> Self {
        let base = dirs::data_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("permagent")
            .join("models")
            .join("voice");
        Self {
            model_path: base.join("kokoro-v1.0.onnx"),
            voices_path: base.join("voices-v1.0.bin"),
        }
    }

    pub fn models_exist(&self) -> bool {
        self.model_path.exists() && self.voices_path.exists()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_npz(entries: &[(&str, Vec<u8>)]) -> tempfile::NamedTempFile {
        use std::io::Write;
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut zip = zip::ZipWriter::new(file.reopen().unwrap());
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in entries {
            zip.start_file(*name, opts).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
        file
    }

    fn npy(floats: &[f32]) -> Vec<u8> {
        let mut out = b"\x93NUMPY\x01\x00".to_vec();
        out.extend_from_slice(&6u16.to_le_bytes());
        out.extend_from_slice(b"{}    ");
        for f in floats {
            out.extend_from_slice(&f.to_le_bytes());
        }
        out
    }

    #[test]
    fn load_npz_reads_a_voice_entry() {
        let file = write_npz(&[("af_test.npy", npy(&[0.25, -1.5]))]);
        let styles = VoiceStyles::load_npz(file.path()).unwrap();
        assert_eq!(styles.styles.get("af_test").unwrap(), &vec![0.25, -1.5]);
    }

    #[test]
    fn load_npz_rejects_an_entry_over_the_size_cap() {
        let big = vec![0u8; (MAX_NPZ_ENTRY_BYTES + 1) as usize];
        let file = write_npz(&[("bomb.npy", big)]);
        let err = VoiceStyles::load_npz(file.path())
            .err()
            .expect("must reject");
        assert!(err.to_string().contains("too large"), "{err:#}");
    }

    #[test]
    fn read_side_cap_rejects_a_stream_that_outgrows_the_limit() {
        let mut over = std::io::Cursor::new(vec![0u8; 11]);
        assert!(read_to_end_capped(&mut over, 10).is_err());
        let mut exact = std::io::Cursor::new(vec![0u8; 10]);
        assert_eq!(read_to_end_capped(&mut exact, 10).unwrap().len(), 10);
    }

    fn small_limits() -> NpzLimits {
        NpzLimits {
            entries: 4,
            entry_bytes: 1024,
            total_bytes: 1500,
        }
    }

    #[test]
    fn load_npz_does_not_follow_hostile_entry_names() {
        // Entry names are only used as map keys, never as filesystem paths:
        // nothing may appear next to, above or below the archive.
        let base = tempfile::tempdir().unwrap();
        let nested = base.path().join("a/b");
        std::fs::create_dir_all(&nested).unwrap();
        let archive = nested.join("voices.bin");
        {
            use std::io::Write;
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
            let opts = zip::write::SimpleFileOptions::default();
            for name in ["../../escape.npy", "/abs/escape.npy", "..\\..\\win.npy"] {
                zip.start_file(name, opts).unwrap();
                zip.write_all(&npy(&[1.0])).unwrap();
            }
            zip.finish().unwrap();
        }
        fn files(dir: &Path, out: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    files(&path, out);
                } else {
                    out.push(path);
                }
            }
        }
        let styles = VoiceStyles::load_npz(&archive).unwrap();
        assert!(styles.styles.contains_key("../../escape"));
        let mut found = Vec::new();
        files(base.path(), &mut found);
        assert_eq!(found, vec![archive], "loading must not write any file");
        assert!(!Path::new("/abs/escape.npy").exists());
    }

    #[test]
    fn load_npz_counts_what_is_really_decompressed_not_what_is_declared() {
        // An honest 1 MiB entry whose central directory claims 10 bytes.
        let file = write_npz(&[("liar.npy", vec![0u8; 1 << 20])]);
        let mut bytes = std::fs::read(file.path()).unwrap();
        let at = bytes
            .windows(4)
            .position(|w| w == b"PK\x01\x02")
            .expect("central directory");
        bytes[at + 24..at + 28].copy_from_slice(&10u32.to_le_bytes());
        std::fs::write(file.path(), bytes).unwrap();
        let err = VoiceStyles::load_npz_with_limits(file.path(), small_limits())
            .err()
            .expect("must reject");
        // zip 9 enforces the declared size itself; our read cap is the second
        // line. Either way the entry is refused.
        let message = format!("{err:#}");
        assert!(
            message.contains("exceeds") || message.contains("larger than its declared"),
            "{message}"
        );
    }

    #[test]
    fn load_npz_bounds_the_total_not_just_each_entry() {
        let entries: Vec<(String, Vec<u8>)> = (0..3)
            .map(|i| (format!("v{i}.npy"), vec![0u8; 700]))
            .collect();
        let refs: Vec<(&str, Vec<u8>)> = entries
            .iter()
            .map(|(n, d)| (n.as_str(), d.clone()))
            .collect();
        let file = write_npz(&refs);
        let err = VoiceStyles::load_npz_with_limits(file.path(), small_limits())
            .err()
            .expect("must reject");
        assert!(format!("{err:#}").contains("exceeds"), "{err:#}");
        // Two such entries fit.
        let file = write_npz(&refs[..2]);
        VoiceStyles::load_npz_with_limits(file.path(), small_limits()).unwrap();
    }

    #[test]
    fn load_npz_bounds_the_number_of_entries() {
        let entries: Vec<(String, Vec<u8>)> = (0..5)
            .map(|i| (format!("v{i}.npy"), vec![0u8; 8]))
            .collect();
        let refs: Vec<(&str, Vec<u8>)> = entries
            .iter()
            .map(|(n, d)| (n.as_str(), d.clone()))
            .collect();
        let file = write_npz(&refs);
        let err = VoiceStyles::load_npz_with_limits(file.path(), small_limits())
            .err()
            .expect("must reject");
        assert!(err.to_string().contains("too many entries"), "{err:#}");
    }

    // ── Real-dictionary pronunciation tests ──
    //
    // These build an actual misaki G2P. That needs NO downloaded assets — the
    // dictionaries and tagger are embedded in the crate — so unlike the
    // synthesis test below they run in CI. `phonemize` is the whole
    // pronunciation decision, so this is where the reported bugs are pinned
    // against ground truth rather than against a hand-written fake.

    fn real_g2p() -> G2P {
        G2P::new(Language::EnglishGB)
    }

    /// Strip the zero-width joiners misaki emits inside vowel digraphs, so
    /// comparisons read the way the phonemes actually sound.
    fn clean(s: &str) -> String {
        s.replace('\u{200d}', "")
    }

    /// Every symbol the unknown-word fallback can emit must be a Kokoro token;
    /// an unknown symbol would be dropped silently by `phonemes_to_tokens`.
    #[test]
    fn oov_fallback_only_emits_kokoro_symbols() {
        let vocab = build_vocab();
        for word in [
            "upneen",
            "tabouli",
            "taideta",
            "zorvane",
            "kaplin",
            "wrexham",
            "knightly",
            "cinchique",
            "jaxon",
            "gyre",
            "thuringer",
            "phlox",
            "quorvath",
            "sionation",
            "yarrow",
            "ayby",
            "oughton",
            "beautiful",
            "strengths",
            "xylo",
        ] {
            if let Some(ipa) = crate::voice::oov_fallback::fallback_ipa(word) {
                for ch in ipa.chars() {
                    assert!(
                        vocab.contains_key(&ch),
                        "{word} → {ipa}: '{ch}' is not a Kokoro symbol"
                    );
                }
            }
        }
    }

    /// V-07/D5: an unknown word is substituted, never a reason to refuse or
    /// drop the sentence; every other word survives.
    #[test]
    fn unknown_words_are_substituted_and_the_sentence_survives() {
        let sentence = "Upneen is on the tide list.";
        let plan = plan_substitution(sentence, sentence, &["upneen".to_string()]);
        assert_eq!(plan.text, sentence, "a substituted word stays in the text");
        assert_eq!(plan.subs.len(), 1);
        assert_eq!(plan.subs[0].display, "Upneen");
        assert!(plan.subs[0].ipa.is_some());
        assert_eq!(plan.overlay.len(), 1);
        assert_eq!(plan.overlay[0].0, "upneen");
    }

    #[test]
    fn an_unvoiceable_word_is_dropped_alone_not_the_sentence() {
        let sentence = "Check zzqxwv before lunch.";
        let plan = plan_substitution(sentence, sentence, &["zzqxwv".to_string()]);
        assert_eq!(plan.text, "Check before lunch.");
        assert_eq!(plan.subs[0].ipa, None);
        let end = "Then check zzqxwv.";
        let plan = plan_substitution(end, end, &["zzqxwv".to_string()]);
        assert_eq!(plan.text, "Then check.", "the closing mark survives");
    }

    #[test]
    fn short_acronyms_keep_their_spelling_and_are_not_queued() {
        let sentence = "Ask AWS and Tavily.";
        let plan = plan_substitution(
            sentence,
            sentence,
            &["aws".to_string(), "tavilyx".to_string()],
        );
        assert!(plan.subs.iter().all(|s| s.word != "aws"), "{:?}", plan.subs);
    }

    /// The real G2P, end to end: an unknown name yields phonemes with no
    /// letter-name run and is reported as a substitution.
    #[test]
    fn real_g2p_substitutes_instead_of_spelling() {
        let g2p = real_g2p();
        let (ipa, subs) =
            phonemize_with_substitution(&g2p, "Upneen is here.", &PronunciationLexicon::default())
                .unwrap();
        assert_eq!(subs.len(), 1, "{subs:?}");
        assert_eq!(subs[0].word, "upneen");
        let fallback = crate::voice::oov_fallback::fallback_ipa("upneen").unwrap();
        assert!(ipa.contains(&fallback), "{ipa} should carry {fallback}");
        let (_, none) = phonemize_with_substitution(
            &g2p,
            "Plain words only.",
            &PronunciationLexicon::default(),
        )
        .unwrap();
        assert!(none.is_empty());
    }

    /// The business words the owner hears every
    /// day, pinned at the G2P layer (no Kokoro or voice assets needed). Set
    /// `PRON_PIN_DUMP=1` to print a fresh table after a deliberate change.
    const PINNED_PHONEMES: &[(&str, &str)] = &[
        ("leads", "liːdz"),
        ("Leads", "liːdz"),
        ("LEADS", "liːdz"),
        ("conversions", "kənvˈɜːʃənz"),
        ("churn", "tʃˈɜːn"),
        ("cohort", "kˈəʊhɔːt"),
        ("analytics", "ˌanɐlˈɪtɪks"),
        ("SaaS", "sˈas"),
        ("signups", "sˈaɪnʌps"),
        ("signup", "sˈaɪnʌp"),
        ("onboarding", "ˈɒnbɔːdɪŋ"),
        ("dashboard", "dˈaʃbɔːd"),
        ("pageviews", "pˈeɪdʒvjuːz"),
        ("referrer", "ɹɪfˈɜːɹə"),
        ("UTM", "jˌuːtˌiːˈɛm"),
        ("SEO", "ˌɛsˌiːˈəʊ"),
        ("CTA", "sˌiːtˌiːˈeɪ"),
        ("API", "ˌeɪpˌiːˈaɪ"),
        ("KPIs", "kˌeɪpˌiːˈaɪz"),
        ("ROI", "ˌɑːˌəʊˈaɪ"),
        ("CRM", "sˌiːˌɑːˈɛm"),
        ("B2B", "bˌiːtˌuːbˈiː"),
        ("MRR", "ˌɛmˌɑːˈɑː"),
        ("ARR", "ˌeɪˌɑːˈɑː"),
        ("LTV", "ˌɛltˌiːvˈiː"),
        ("CAC", "sˌiːˌeɪsˈiː"),
        ("CTR", "sˌiːtˌiːˈɑː"),
        ("webhook", "wˈɛbhʊk"),
        ("frontend", "fɹˈʌntɛnd"),
        ("shopify", "ʃˈɒpɪfaɪ"),
        ("OAuth", "ˈəʊɔːθ"),
        ("backlinks", "bˈak lˈɪŋks"),
        ("bounce rate", "bˈaʊns ɹˈeɪt"),
        ("retention", "ɹɪtˈɛnʃən"),
        ("attribution", "ɐtɹɪbjˈuːʃən"),
        ("newsletter", "njˈuːzlɛtə"),
        ("landing page", "lˈandɪŋ pˈeɪdʒ"),
        ("unsubscribe", "ˌʌnsəbskɹˈIb"),
        ("upsell", "ˈʌpsɛl"),
        ("freemium", "fɹˈiːmɪəm"),
        ("checkout", "tʃˈɛkaʊt"),
        ("pipeline", "pˈaɪplaɪn"),
        ("stakeholder", "stˈeɪkhəʊldə"),
        ("the robots.txt file", "ðə ɹˈəʊbɒts dˈɒt tˈɛkst fˈaɪl"),
        (
            "a 24.5% click-through rate",
            "ɐ twˈɛnti fˈɔː pˈɔɪnt fˈaɪv pəsˈɛnt klˈɪk θɹuː ɹˈeɪt",
        ),
        (
            "churn is 3.2% now",
            "tʃˈɜːn ɪz θɹˈiː pˈɔɪnt tˈuː pəsˈɛnt nˈaʊ",
        ),
        ("cost $42.50", "kˈɒst fˈɔːti tˈuː dˈɒləz fˈɪfti sˈɛnts"),
        ("the 3rd of March", "ðə θˈɜːd ɒv mˈɑːtʃ"),
        (
            "about 1.2k views",
            "ɐbˌaʊt wˈɒn pˈɔɪnt tˈuː θˈaʊzənd vjˈuːz",
        ),
        ("up 1.5x", "ˌʌp wˈɒn pˈɔɪnt fˈaɪv tˈaɪmz"),
    ];

    #[test]
    fn business_words_have_pinned_phonemes() {
        let g2p = real_g2p();
        let lex = technical_lexicon();
        let dump = std::env::var("PRON_PIN_DUMP").is_ok();
        let mut wrong = Vec::new();
        for (text, expected) in PINNED_PHONEMES {
            let (spoken, _) = phonemize(&g2p, text, &lex).unwrap();
            let spoken = clean(&spoken)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if dump {
                println!("        ({text:?}, {spoken:?}),");
            } else if spoken != *expected {
                wrong.push(format!("{text}: expected {expected}, got {spoken}"));
            }
        }
        assert!(wrong.is_empty(), "phonemes changed:\n{}", wrong.join("\n"));
    }

    #[test]
    fn every_pronunciation_table_symbol_is_a_kokoro_token() {
        let vocab = build_vocab();
        for ipa in crate::voice::pronunciations::all_ipa() {
            for ch in ipa.chars() {
                assert!(
                    ch == '\u{200d}' || vocab.contains_key(&ch),
                    "{ch:?} in {ipa} is not in the Kokoro vocabulary"
                );
            }
        }
    }

    #[test]
    fn sentence_splitting_keeps_file_names_and_decimals_whole() {
        assert_eq!(
            split_sentences("Ask Dr. Jones about U.S. tariffs. Then call back."),
            vec!["Ask Dr. Jones about U.S. tariffs.", "Then call back."]
        );
        assert_eq!(
            split_sentences("Check the robots.txt file. Then the sitemap."),
            vec!["Check the robots.txt file.", "Then the sitemap."]
        );
        assert_eq!(
            split_sentences("That is a 24.5% click-through rate! Great."),
            vec!["That is a 24.5% click-through rate!", "Great."]
        );
    }

    #[test]
    fn ordinary_business_sentences_reach_misaki_untouched() {
        // Context rules for noun/verb pairs were removed: these were all read
        // correctly by misaki and must stay one plain text segment.
        let lex = technical_lexicon();
        for s in [
            "the numbers are not present",
            "Which records changed?",
            "I will send you project updates",
            "give me some content ideas",
            "last minute changes arrived",
            "Read the email I sent yesterday",
            "revenue rose to record highs",
            "she has read access",
        ] {
            assert_eq!(
                plan_segments(s, &lex),
                vec![Segment::Text(s.to_string())],
                "{s}"
            );
        }
    }

    #[test]
    fn an_override_never_leaves_a_double_space_and_apr_is_not_april() {
        let g2p = real_g2p();
        let lex = technical_lexicon();
        let (out, _) = phonemize(&g2p, "we got new leads today", &lex).unwrap();
        assert!(!out.contains("  "), "{out:?}");
        assert!(out.contains("liːdz"), "{out}");
        let (apr, _) = phonemize(&g2p, "APR", &lex).unwrap();
        let (april, _) = phonemize(&g2p, "April", &lex).unwrap();
        assert_ne!(clean(&apr), clean(&april), "APR stays spelled out");
    }

    #[test]
    fn product_names_henry_says_are_seeded() {
        let lex = technical_lexicon();
        for name in ["tavily", "deepseek", "minimax", "ollama", "qwen"] {
            assert!(lex.get(name).is_some(), "{name} must be seeded (V-09)");
        }
    }

    #[test]
    fn proptech_is_spoken_not_spelled() {
        let g2p = real_g2p();
        let lex = PronunciationLexicon::default();

        // Ground truth: what misaki does with the word UNTOUCHED. Without the
        // espeak fallback this is the letter-by-letter spelling that shipped.
        let (raw, _) = g2p.g2p("proptech").unwrap();
        // And what it produces for the decomposition.
        let (parts, _) = g2p.g2p("prop tech").unwrap();

        let (got, unresolved) = phonemize(&g2p, "proptech", &lex).unwrap();

        assert_eq!(
            clean(&got),
            clean(&parts),
            "expected the compound to phonemize as its parts"
        );
        assert_ne!(
            clean(&got),
            clean(&raw),
            "expected to DIFFER from the untouched (letter-spelled) form"
        );
        assert!(
            unresolved.is_empty(),
            "a resolved compound must not be reported unresolved: {unresolved:?}"
        );
    }

    #[test]
    fn common_product_compounds_resolve_against_the_real_dictionary() {
        let g2p = real_g2p();
        let lex = PronunciationLexicon::default();
        for (word, respelling) in [
            ("webhook", "web hook"),
            ("dogfood", "dog food"),
            ("changelog", "change log"),
            ("toolchain", "tool chain"),
            ("devops", "dev ops"),
        ] {
            let (got, _) = phonemize(&g2p, word, &lex).unwrap();
            let (want, _) = g2p.g2p(respelling).unwrap();
            assert_eq!(
                clean(&got),
                clean(&want),
                "{word} should sound like {respelling}"
            );
        }
    }

    #[test]
    fn live_session_acronyms_and_dropped_g_do_not_fall_back_to_spelling() {
        let g2p = real_g2p();
        let lex = technical_lexicon();
        let (_, unresolved) = phonemize(
            &g2p,
            "ChatGPT referrals, SEO, USA, and I'm doin' well.",
            &lex,
        )
        .unwrap();
        assert!(
            unresolved.is_empty(),
            "live-session words must have explicit speech forms: {unresolved:?}"
        );
    }

    /// "coworking" is IN misaki's dictionary and WRONG there — kˈaʊɜːkɪŋ, the
    /// vowel of COW with no /w/. Being "known", the compound splitter never
    /// touches it, so only the built-in override can fix it. This asserts the
    /// override is actually reached at synthesis.
    #[test]
    fn the_corrupt_coworking_entry_is_overridden() {
        let g2p = real_g2p();
        let (dictionary_form, _) = g2p.g2p("coworking").unwrap();
        assert!(
            clean(&dictionary_form).starts_with("kˈaʊ"),
            "upstream dictionary changed; re-check the override. got {}",
            clean(&dictionary_form)
        );

        let (spoken, _) = phonemize(&g2p, "coworking", &technical_lexicon()).unwrap();
        assert!(
            clean(&spoken).starts_with("kˈəʊ"),
            "coworking must be said with the vowel of COAT: got {}",
            clean(&spoken)
        );
        assert!(clean(&spoken).contains('w'), "and must contain a /w/");
    }

    /// A respelling is only as good as its parts being real words, and this is
    /// the signal `phonemize_text` rejects on. Found by live testing, not by the
    /// fake-dictionary tests: teaching "permagent" as "per ma jent" derived
    /// "pɜː mˈɑː dʒˈeɪ ˈiː ˈɛn tˈiː" — "per mah JAY-EE-EN-TEE" — because "jent"
    /// is not a word, and the save reported SUCCESS. Swapping in a real word
    /// ("gent") must resolve cleanly.
    #[test]
    fn a_respelling_built_from_non_words_is_detectable() {
        let g2p = real_g2p();
        let lex = PronunciationLexicon::default();

        let (_, bad) = phonemize(&g2p, "per ma jent", &lex).unwrap();
        assert!(
            bad.contains(&"jent".to_string()),
            "'jent' is not a word and must be reported so the save can be refused: {bad:?}"
        );

        let (_, good) = phonemize(&g2p, "per ma gent", &lex).unwrap();
        assert!(
            good.is_empty(),
            "a respelling of real words must resolve cleanly: {good:?}"
        );
    }

    #[test]
    fn a_refused_syllable_names_a_swap_that_would_save() {
        assert_eq!(suggest_respell_part("speth"), Some("'seth' or 'else peth'"));
        assert_eq!(suggest_respell_part("ayn"), Some("'ine' or 'in'"));
        assert_eq!(suggest_respell_part("jent"), Some("'gent'"));
        assert!(
            suggest_respell_part("zzqxwv").is_none(),
            "unknown junk gets the generic hint, not a fake swap"
        );
    }

    /// A word with no safe split is reported so it reaches the review queue
    /// instead of being silently spelled out.
    #[test]
    fn an_unsplittable_unknown_word_is_reported() {
        let g2p = real_g2p();
        let (_, unresolved) = phonemize(&g2p, "zzqxwv", &PronunciationLexicon::default()).unwrap();
        assert_eq!(unresolved, vec!["zzqxwv".to_string()]);
    }

    /// A taught word wins over everything: dictionary, corruption and splitter.
    #[test]
    fn a_taught_pronunciation_is_authoritative() {
        let g2p = real_g2p();
        let lex = PronunciationLexicon::from_pairs([("proptech", "ZZZ")]);
        let (got, _) = phonemize(&g2p, "proptech.", &lex).unwrap();
        assert_eq!(
            got, "ZZZ.",
            "override applies and keeps sentence punctuation"
        );
    }

    /// An ordinary sentence must be untouched by any of this.
    #[test]
    fn plain_english_is_unaffected() {
        let g2p = real_g2p();
        let sentence = "I will open the project and read the notes aloud.";
        let (got, unresolved) =
            phonemize(&g2p, sentence, &PronunciationLexicon::default()).unwrap();
        let (want, _) = g2p.g2p(sentence).unwrap();
        assert_eq!(clean(&got), clean(&want));
        assert!(unresolved.is_empty(), "{unresolved:?}");
    }

    /// Proves `voice_id` actually routes through to Kokoro synthesis: two
    /// distinct non-default voices produce different waveforms for the same
    /// text, and a bogus key is rejected (so a silent fallback to the default
    /// voice can't masquerade as success). Loads the real ~325MB model, so
    /// `#[ignore]`d — run with the assets present:
    ///   cargo test -p permagent-daemon --lib ort_kokoro -- --ignored --nocapture
    #[test]
    #[ignore]
    fn voice_id_routes_through_to_kokoro() {
        let paths = OrtKokoroModelPaths::default_paths();
        assert!(
            paths.models_exist(),
            "voice models absent at {:?} — cannot run synthesis test",
            paths.model_path
        );
        let tts = OrtKokoroTts::new(&paths.model_path, &paths.voices_path, "bm_lewis")
            .expect("load Kokoro");

        let text = "Hello there, this is a voice routing test.";
        let cfg = |v: &str| TtsConfig {
            voice_id: Some(v.to_string()),
            speed: 1.0,
            lexicon: None,
        };

        // Two non-default, non-seed British females (default=bm_lewis, seed=bf_emma).
        let a = tts
            .synthesize(text, &cfg("bf_isabella"))
            .expect("synth bf_isabella");
        let b = tts
            .synthesize(text, &cfg("bf_alice"))
            .expect("synth bf_alice");

        assert!(!a.samples.is_empty(), "produced no audio");
        assert_eq!(a.sample_rate, 24_000, "unexpected Kokoro sample rate");
        assert_ne!(
            a.samples, b.samples,
            "voice_id not routing through — identical audio for different voices"
        );

        // A key absent from the pack must error, not silently fall back.
        assert!(
            tts.synthesize(text, &cfg("zz_not_a_voice")).is_err(),
            "bogus voice_id should be rejected"
        );
    }

    #[test]
    fn session_options_default_to_the_shipped_cpu_setup() {
        let d = KokoroSessionOptions::default();
        assert_eq!(
            (d.provider, d.intra_threads, d.inter_threads),
            (KokoroProvider::Cpu, 4, 4)
        );
        assert_eq!(KokoroSessionOptions::from_values(None, None), d);
        let coreml = KokoroSessionOptions::from_values(Some("CoreML"), Some("6"));
        assert_eq!(coreml.provider, KokoroProvider::CoreMl);
        assert_eq!(coreml.intra_threads, 6);
        // Junk keeps the defaults.
        assert_eq!(KokoroSessionOptions::from_values(Some("gpu"), Some("0")), d);
        assert_eq!(KokoroSessionOptions::from_values(None, Some("abc")), d);
    }

    /// Real-time factor of Kokoro on the installed model files (read-only), for
    /// the same text under several session setups. Never plays audio.
    ///   cargo test -p permagent-daemon --lib kokoro_rtf_bench -- --ignored --nocapture
    /// Add `--features kokoro-coreml` to include the CoreML provider.
    #[test]
    #[ignore]
    fn kokoro_rtf_bench() {
        let paths = OrtKokoroModelPaths::default_paths();
        assert!(
            paths.models_exist(),
            "voice models absent at {:?}",
            paths.model_path
        );
        // Generic text: no transcript from the owner's sessions.
        let texts = [
            "Sure, I can do that.",
            "The harbor opens at six, and the first ferry leaves a few minutes later.",
        ];
        let mut setups = vec![
            ("cpu intra4", KokoroSessionOptions::default()),
            (
                "cpu intra6",
                KokoroSessionOptions {
                    intra_threads: 6,
                    ..Default::default()
                },
            ),
            (
                "cpu intra8",
                KokoroSessionOptions {
                    intra_threads: 8,
                    ..Default::default()
                },
            ),
        ];
        if cfg!(feature = "kokoro-coreml") {
            setups.push((
                "coreml",
                KokoroSessionOptions {
                    provider: KokoroProvider::CoreMl,
                    ..Default::default()
                },
            ));
        }
        for (label, options) in setups {
            let tts = OrtKokoroTts::with_options(
                &paths.model_path,
                &paths.voices_path,
                "bm_lewis",
                options,
            )
            .expect("load Kokoro");
            let cfg = TtsConfig {
                voice_id: None,
                speed: 1.0,
                lexicon: None,
            };
            tts.synthesize(texts[0], &cfg).expect("warm-up");
            for text in texts {
                let mut rtfs = Vec::new();
                let mut firsts = Vec::new();
                for _ in 0..5 {
                    let started = std::time::Instant::now();
                    let audio = tts.synthesize(text, &cfg).expect("synth");
                    let took = started.elapsed().as_secs_f64();
                    let secs = audio.samples.len() as f64 / audio.sample_rate as f64;
                    rtfs.push(took / secs);
                    firsts.push(took);
                }
                rtfs.sort_by(|a, b| a.partial_cmp(b).unwrap());
                firsts.sort_by(|a, b| a.partial_cmp(b).unwrap());
                println!(
                    "KOKORO_BENCH setup={label} chars={} median_rtf={:.3} median_ms={:.0}",
                    text.len(),
                    rtfs[rtfs.len() / 2],
                    firsts[firsts.len() / 2] * 1000.0
                );
            }
        }
    }

    // ── Pronunciation lexicon (model-free) ──

    #[test]
    fn claude_code_resolves_in_lexicon() {
        let lex = technical_lexicon();
        // Case-insensitive lookup of the headline term.
        assert!(lex.get("Claude Code").is_some(), "Claude Code must resolve");
        assert_eq!(lex.get("Claude Code"), lex.get("claude code"));
        assert!(lex.get("claude").is_some());
    }

    #[test]
    fn user_lexicon_overlays_seeded_pronunciations() {
        let seeded = technical_lexicon();
        let unrelated_user =
            PronunciationLexicon::from_pairs([("unrelated", "user-unrelated-ipa")]);
        let effective = effective_lexicon(&seeded, Some(&unrelated_user));

        assert_eq!(
            effective.get("spectral"),
            seeded.get("spectral"),
            "an unrelated user entry must not hide seeded pronunciations"
        );

        let overriding_user =
            PronunciationLexicon::from_pairs([("permagent", "user-permagent-ipa")]);
        let effective = effective_lexicon(&seeded, Some(&overriding_user));
        assert_eq!(
            effective.get("permagent"),
            Some("user-permagent-ipa"),
            "a user pronunciation must override the matching seed"
        );
    }

    #[test]
    fn plan_substitutes_claude_code_phrase() {
        let lex = technical_lexicon();
        let segs = plan_segments("open Claude Code now", &lex);
        // Expect: Text("open") , Override(claude code) , Text("now")
        let claude_code = lex.get("claude code").unwrap().to_string();
        assert_eq!(
            segs,
            vec![
                Segment::Text("open".into()),
                Segment::Override(claude_code),
                Segment::Text("now".into()),
            ],
        );
    }

    #[test]
    fn plan_prefers_longest_phrase() {
        // "claude code" (2 words) wins over "claude" (1 word).
        let lex = technical_lexicon();
        let segs = plan_segments("Claude Code", &lex);
        assert_eq!(
            segs,
            vec![Segment::Override(lex.get("claude code").unwrap().into())],
        );
    }

    #[test]
    fn plan_preserves_trailing_punctuation() {
        let lex = technical_lexicon();
        let segs = plan_segments("see the API.", &lex);
        let api = lex.get("api").unwrap();
        assert_eq!(
            segs,
            vec![
                Segment::Text("see the".into()),
                Segment::Override(format!("{api}.")),
            ],
        );
    }

    #[test]
    fn plan_no_hit_is_single_text_segment() {
        // The common path: no lexicon term → one Text segment, so the caller's
        // behavior is identical to plain G2P.
        let lex = technical_lexicon();
        assert_eq!(
            plan_segments("just ordinary words here", &lex),
            vec![Segment::Text("just ordinary words here".into())],
        );
    }

    #[test]
    fn permagent_resolves_as_a_word_not_spelled_out() {
        // #516: "Permagent" was spoken letter-by-letter. It must now resolve to
        // a single phoneme override (a real word), case-insensitively.
        let lex = technical_lexicon();
        let expected = lex.get("permagent").expect("permagent must resolve");
        assert!(!expected.is_empty());
        assert_eq!(lex.get("Permagent"), Some(expected), "case-insensitive");
        assert_eq!(lex.get("PERMAGENT"), Some(expected), "case-insensitive");

        // In a sentence: the term becomes one Override segment, surrounded by
        // ordinary G2P Text.
        let segs = plan_segments("welcome to Permagent today", &lex);
        assert_eq!(
            segs,
            vec![
                Segment::Text("welcome to".into()),
                Segment::Override(expected.to_string()),
                Segment::Text("today".into()),
            ],
        );

        // The other coined names resolve too.
        for name in ["permagentd", "spectral", "kinrows"] {
            assert!(lex.get(name).is_some(), "'{name}' must resolve");
        }
    }

    #[test]
    fn last_night_story_names_are_spoken_not_spelled() {
        let lex = technical_lexicon();
        for name in [
            "elspeth",
            "princess elspeth",
            "taran",
            "taran the pigkeeper",
            "barty",
            "barty the troll",
            "prydain",
            "prideine",
        ] {
            let ipa = lex
                .get(name)
                .unwrap_or_else(|| panic!("{name} must be seeded"));
            assert!(
                !ipa.chars()
                    .all(|c| c.is_ascii_uppercase() || c == ' ' || c == 'ː'),
                "{name} looks letter-spelled: {ipa}"
            );
        }
        let segs = plan_segments(
            "Princess Elspeth met Taran the Pigkeeper and Barty the Troll.",
            &lex,
        );
        let overrides = segs
            .iter()
            .filter(|s| matches!(s, Segment::Override(_)))
            .count();
        assert!(
            overrides >= 3,
            "all three story names must hit the lexicon: {segs:?}"
        );
    }

    #[test]
    fn curly_shouldve_hits_the_contraction_lexicon() {
        let lex = technical_lexicon();
        let g2p = real_g2p();
        let (ipa, unresolved) = phonemize(&g2p, "He should\u{2019}ve stayed.", &lex).unwrap();
        assert!(
            unresolved.is_empty(),
            "should've must not be spelled: {unresolved:?}"
        );
        assert!(
            lex.get("should've").is_some(),
            "ASCII should've must be in the lexicon"
        );
        assert!(
            ipa.contains('ʃ') || ipa.contains("ʃ"),
            "should've must sound like SHOULD, not 've-ray': {ipa}"
        );
    }

    #[test]
    fn lexicon_matches_whole_words_only_not_substrings() {
        // Word-boundary guarantee: a longer word that merely CONTAINS a lexicon
        // key as a substring must not be mangled — only whole tokens match.
        let lex = technical_lexicon();
        // "spectrally" contains "spectral"; "permagently" contains "permagent".
        let segs = plan_segments("spectrally permagently", &lex);
        assert_eq!(
            segs,
            vec![Segment::Text("spectrally permagently".into())],
            "substrings inside longer words must stay as plain G2P text"
        );
    }

    #[test]
    fn lexicon_phonemes_tokenize_against_vocab() {
        // Every override must be expressible in the Kokoro vocab, else the
        // phonemes are silently dropped at tokenization.
        let vocab = build_vocab();
        for (surface, ipa) in technical_lexicon().entries.iter() {
            let tokens = phonemes_to_tokens(ipa, &vocab);
            // start pad + at least one real phoneme + end pad
            assert!(
                tokens.len() > 2,
                "'{surface}' phonemes '{ipa}' produced no vocab tokens"
            );
        }
    }
}
