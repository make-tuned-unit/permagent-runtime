//! Data-driven pronunciation fixes for words misaki's English G2P gets wrong.
//!
//! misaki-rs has no espeak fallback and its British dictionary is flat: each
//! spelling has exactly one reading, so every noun/verb pair ("to use" vs "the
//! use", "close the tab" vs "a close call", "record the call" vs "a new
//! record") is read the same way whatever the sentence says. This module holds
//!
//! * `HETERONYMS`: words with two readings plus the neighbouring words that
//!   make one reading certain. A rule only fires on positive evidence; when
//!   the context is ambiguous the word is left to misaki, exactly as before.
//! * `acronym_ipa`: letter-by-letter readings for business acronyms (ROI,
//!   KPI, MRR, ...) which misaki otherwise reads as words or spells with a
//!   stress on every letter.
//! * `BUSINESS_WORDS`: product and analytics vocabulary that misaki spells out
//!   or mis-stresses.
//!
//! Everything is plain data over `&str`; edit a table to retune a word. No
//! model, no I/O, and no user-specific vocabulary lives here (user names come
//! from the runtime entity list and the taught-pronunciation store).
//!
//! Values are Kokoro IPA as used by `technical_lexicon` (`a` is the vowel of
//! "cat", `ɹ` the English r, `ɡ` the U+0261 g).

/// Words that make the NEXT-word-is-a-verb reading certain: modals, "to",
/// negations, pronouns that take a bare verb, and politeness markers.
const VERB_PREV: &[&str] = &[
    "to",
    "will",
    "would",
    "can",
    "could",
    "should",
    "must",
    "may",
    "might",
    "shall",
    "please",
    "not",
    "don't",
    "doesn't",
    "didn't",
    "won't",
    "can't",
    "cannot",
    "wouldn't",
    "couldn't",
    "shouldn't",
    "never",
    "always",
    "just",
    "also",
    "then",
    "let's",
    "i",
    "we",
    "you",
    "they",
];

/// Words that make a third-person-singular verb ("it uses") certain.
const VERB3_PREV: &[&str] = &[
    "he", "she", "it", "who", "everyone", "someone", "anyone", "nobody", "which",
];

/// Words that start a noun phrase, so the next word is a noun or adjective.
const NOUN_PREV: &[&str] = &[
    "the", "a", "an", "this", "that", "these", "those", "my", "your", "our", "their", "his", "her",
    "its", "new", "latest", "last", "next", "one", "another", "every", "each", "some", "any", "no",
    "same", "such", "main", "big", "small", "first", "second", "third", "of",
];

/// Words that follow an imperative verb at the start of a sentence ("Use the
/// ...", "Record this ..."). Requiring one of these keeps "Present value" and
/// "Record sales" (nouns) out of the rule.
const IMPERATIVE_OBJECT_NEXT: &[&str] = &[
    "the", "a", "an", "this", "that", "it", "them", "these", "those", "my", "our", "your", "all",
    "me", "us", "each", "every", "any", "some", "its", "their", "his", "her",
];

/// Modals and negations that make a following past-tense reading impossible
/// ("please read", "will read"). Pronouns are NOT here: "I read it yesterday".
const MODAL_PREV: &[&str] = &[
    "to",
    "will",
    "would",
    "can",
    "could",
    "should",
    "must",
    "may",
    "might",
    "shall",
    "please",
    "not",
    "don't",
    "doesn't",
    "didn't",
    "won't",
    "can't",
    "cannot",
    "wouldn't",
    "couldn't",
    "shouldn't",
    "never",
    "always",
    "then",
    "let's",
];

/// What follows a perfect-tense "read" ("has read the report").
const PAST_OBJECT_NEXT: &[&str] = &[
    "it", "the", "a", "an", "that", "this", "them", "my", "your", "our", "his", "her", "their",
    "all", "every", "both", "about", "through", "these", "those", "each",
];

/// After "to", a verb needs a plain object: "to increase sales" but not "rose
/// to record highs" or "switch to project settings".
const TO_OBJECT_NEXT: &[&str] = &[
    "the",
    "a",
    "an",
    "this",
    "that",
    "it",
    "them",
    "these",
    "those",
    "my",
    "our",
    "your",
    "all",
    "me",
    "us",
    "each",
    "every",
    "any",
    "some",
    "its",
    "their",
    "his",
    "her",
    "sales",
    "revenue",
    "traffic",
    "conversions",
    "costs",
    "prices",
    "budget",
    "spend",
    "engagement",
    "retention",
    "leads",
    "users",
    "volume",
    "output",
];

/// One reading of a heteronym and the context that selects it.
struct Sense {
    ipa: &'static str,
    /// The previous word is one of these.
    prev: &'static [&'static str],
    /// The next word is one of these.
    next: &'static [&'static str],
    /// Any word of the sentence is one of these.
    anywhere: &'static [&'static str],
    /// Sentence-initial imperative: first word, followed by an object marker.
    imperative: bool,
    /// The sense never applies when the previous word is one of these.
    blocked_prev: &'static [&'static str],
    /// When non-empty, a `prev` match only counts if the next word is one of
    /// these ("has read it", but not "has read access").
    prev_needs_next: &'static [&'static str],
    /// The sense never applies when the next word is one of these.
    not_next: &'static [&'static str],
    /// The sense never applies after a number ("a 2 minute difference").
    not_numeral_prev: bool,
}

const BASE: Sense = Sense {
    ipa: "",
    prev: &[],
    next: &[],
    anywhere: &[],
    imperative: false,
    blocked_prev: &[],
    prev_needs_next: &[],
    not_next: &[],
    not_numeral_prev: false,
};

const fn sense(
    ipa: &'static str,
    prev: &'static [&'static str],
    next: &'static [&'static str],
) -> Sense {
    Sense {
        ipa,
        prev,
        next,
        anywhere: &[],
        imperative: false,
        ..BASE
    }
}

/// A verb sense: after a modal/"to"/pronoun, or as a leading imperative.
const fn verb(ipa: &'static str) -> Sense {
    Sense {
        ipa,
        prev: VERB_PREV,
        next: &[],
        anywhere: &[],
        imperative: true,
        ..BASE
    }
}

/// A verb sense for a third-person-singular form ("it records").
/// A verb sense that also fires on particles after it ("tear it up").
const fn verb_before(ipa: &'static str, next: &'static [&'static str]) -> Sense {
    Sense {
        ipa,
        prev: VERB_PREV,
        next,
        anywhere: &[],
        imperative: true,
        ..BASE
    }
}

/// A verb sense for a third-person-singular form ("it records").
const fn verb3(ipa: &'static str) -> Sense {
    sense(ipa, VERB3_PREV, &[])
}

/// A noun sense chosen by a determiner/adjective in front.
const fn noun(ipa: &'static str) -> Sense {
    sense(ipa, NOUN_PREV, &[])
}

/// word → senses, tried in order; the first sense whose context matches wins.
/// A word that matches no sense is left to misaki.
///
/// For every noun/verb pair the stress moves: "RECord" (noun) vs "reCORD"
/// (verb); the IPA below carries that stress so Kokoro says it the right way.
const HETERONYMS: &[(&str, &[Sense])] = &[
    // ── "use": noun /juːs/, verb /juːz/ ──
    ("use", &[verb("jˈuːz")]),
    ("uses", &[verb3("jˈuːzɪz")]),
    // ── "close": verb /kləʊz/, adjective/adverb /kləʊs/ ──
    ("close", &[verb("klˈəʊz")]),
    // ── "record": noun /ˈrɛkɔːd/, verb /rɪˈkɔːd/ ──
    ("record", &[verb("ɹɪkˈɔːd")]),
    ("records", &[verb3("ɹɪkˈɔːdz")]),
    // ── "present": noun/adjective /ˈprɛzənt/, verb /prɪˈzɛnt/ ──
    ("present", &[verb("pɹɪzˈɛnt")]),
    ("presents", &[verb3("pɹɪzˈɛnts")]),
    // ── "object": noun /ˈɒbdʒɛkt/, verb /əbˈdʒɛkt/ ──
    (
        "object",
        &[sense(
            "əbdʒˈɛkt",
            &[
                "to", "will", "would", "can", "i", "we", "they", "you", "not",
            ],
            &[],
        )],
    ),
    ("objects", &[verb3("əbdʒˈɛkts")]),
    // ── "project": noun /ˈprɒdʒɛkt/, verb /prəˈdʒɛkt/ ──
    ("project", &[sense("pɹədʒˈɛkt", VERB_PREV, &[])]),
    ("projects", &[verb3("pɹədʒˈɛkts")]),
    // ── "increase" / "decrease" ──
    ("increase", &[verb("ɪnkɹˈiːs")]),
    ("increases", &[verb3("ɪnkɹˈiːsɪz")]),
    ("decrease", &[verb("dɪkɹˈiːs")]),
    ("decreases", &[verb3("dɪkɹˈiːsɪz")]),
    // ── other stress-shifting pairs ──
    ("contract", &[sense("kəntɹˈakt", VERB_PREV, &[])]),
    ("progress", &[sense("pɹəɡɹˈɛs", VERB_PREV, &[])]),
    ("permit", &[sense("pəmˈɪt", VERB_PREV, &[])]),
    ("conduct", &[sense("kəndˈʌkt", VERB_PREV, &[])]),
    ("subject", &[sense("səbdʒˈɛkt", VERB_PREV, &[])]),
    ("import", &[noun("ˈɪmpɔːt")]),
    ("export", &[verb("ɛkspˈɔːt")]),
    ("transfer", &[verb("tɹɑːnsfˈɜː")]),
    ("upgrade", &[verb("ʌpɡɹˈeɪd")]),
    ("update", &[verb("ʌpdˈeɪt")]),
    ("reject", &[noun("ɹˈiːdʒɛkt")]),
    ("refund", &[noun("ɹˈiːfʌnd")]),
    ("survey", &[sense("səvˈeɪ", VERB_PREV, &[])]),
    // ── verb "-ate" vs noun/adjective "-ət" ──
    ("separate", &[verb("sˈɛpəɹˌeɪt")]),
    ("estimate", &[noun("ˈɛstɪmət")]),
    ("duplicate", &[noun("djˈuːplɪkət")]),
    ("aggregate", &[noun("ˈaɡɹɪɡət")]),
    ("delegate", &[noun("dˈɛlɪɡət")]),
    // ── "read": past tense /rɛd/ (misaki always says /riːd/) ──
    (
        "read",
        &[
            Sense {
                ipa: "ɹˈɛd",
                prev: &["had", "has", "have", "hadn't", "hasn't", "haven't"],
                prev_needs_next: PAST_OBJECT_NEXT,
                ..BASE
            },
            Sense {
                ipa: "ɹˈɛd",
                anywhere: &["yesterday", "ago", "previously"],
                blocked_prev: MODAL_PREV,
                ..BASE
            },
        ],
    ),
    // ── "lead": the metal /lɛd/ (misaki always says /liːd/) ──
    (
        "lead",
        &[sense(
            "lˈɛd",
            &[],
            &[
                "pipe",
                "pipes",
                "paint",
                "poisoning",
                "weight",
                "weights",
                "acid",
                "shot",
                "bullet",
                "bullets",
                "sheet",
                "foil",
                "glass",
                "ore",
                "solder",
                "contamination",
            ],
        )],
    ),
    // ── "live": adjective /laɪv/ (misaki always says /lɪv/) ──
    (
        "live",
        &[sense(
            "lˈaɪv",
            &["go", "goes", "going", "went", "gone", "went", "is", "are"],
            &[
                "data",
                "stream",
                "streams",
                "streaming",
                "demo",
                "demos",
                "feed",
                "event",
                "events",
                "chat",
                "view",
                "version",
                "site",
                "music",
                "broadcast",
                "updates",
                "update",
                "preview",
                "call",
                "audio",
                "video",
                "session",
                "sessions",
                "mode",
                "reload",
                "traffic",
                "dashboard",
                "results",
                "coverage",
                "support",
                "webinar",
                "translation",
                "transcription",
                "captions",
                "recording",
            ],
        )],
    ),
    ("lives", &[sense("lˈɪvz", VERB3_PREV, &[])]),
    // ── "minute": adjective /maɪˈnjuːt/ ("minute details") ──
    (
        "minute",
        &[Sense {
            not_numeral_prev: true,
            ..sense(
                "maɪnjˈuːt",
                &[],
                &[
                    "detail",
                    "details",
                    "difference",
                    "differences",
                    "change",
                    "changes",
                    "amount",
                    "amounts",
                    "adjustment",
                    "adjustments",
                    "particles",
                    "fraction",
                    "improvement",
                    "improvements",
                    "variation",
                    "variations",
                    "tweaks",
                    "errors",
                ],
            )
        }],
    ),
    // ── "wind": verb /waɪnd/ ──
    (
        "wind",
        &[verb_before("wˈaɪnd", &["up", "down", "back", "around"])],
    ),
    // ── "tear": verb /tɛə/ (misaki: noun /tɪə/) ──
    (
        "tear",
        &[verb_before(
            "tˈɛə",
            &["up", "down", "apart", "off", "through", "open", "out"],
        )],
    ),
    (
        "tears",
        &[sense(
            "tˈɛəz",
            &["he", "she", "it", "who"],
            &["up", "down", "apart", "off"],
        )],
    ),
    // ── "content": adjective /kənˈtɛnt/ ("I am content") ──
    (
        "content",
        &[Sense {
            not_next: &[
                "marketing",
                "strategy",
                "creation",
                "management",
                "writing",
                "team",
                "calendar",
                "plan",
                "library",
                "editor",
                "production",
                "moderation",
                "type",
                "types",
                "marketer",
                "creator",
                "creators",
                "pillars",
                "brief",
                "audit",
            ],
            ..sense(
                "kəntˈɛnt",
                &[
                    "am",
                    "are",
                    "is",
                    "was",
                    "were",
                    "be",
                    "been",
                    "feel",
                    "feels",
                    "felt",
                    "quite",
                    "fairly",
                    "very",
                    "so",
                    "not",
                    "stay",
                    "remain",
                    "remains",
                    "perfectly",
                    "fully",
                    "pretty",
                    "really",
                ],
                &[],
            )
        }],
    ),
    // ── "produce": the noun (fruit and vegetables); misaki says the verb ──
    (
        "produce",
        &[sense(
            "pɹˈɒdjuːs",
            &["fresh", "organic", "local", "seasonal", "farm"],
            &["section", "aisle", "department", "market", "stand"],
        )],
    ),
];

// ── numbers ────────────────────────────────────────────────────────────────
//
// misaki reads "3.2%" as "three two percent" (the point is dropped), "$42.50"
// as "four two five zero", "3rd" as "three R D" and "1.2k" as "one two kay".
// For an analytics assistant that is most of what it says, so numbers are
// rewritten into plain words-and-digits misaki does read correctly.

use regex::{Captures, Regex};
use std::sync::LazyLock;

static RE_FILE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\.(txt|csv|pdf|json|html|css|yaml|yml|xml|png|jpg|zip)\b").expect("file regex")
});
static RE_MONEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\$(\d[\d,]*)(?:\.(\d+))?(?:\s(thousand|million|billion|trillion)\b|(?i:(k|m|b|bn))\b)?",
    )
    .expect("money regex")
});
static RE_SCALE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(\d+(?:\.\d+)?)(k|K|M|B|bn|BN)\b").expect("scale regex"));
static RE_ORDINAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(\d{1,3})(?:st|nd|rd|th)\b").expect("ordinal regex"));
static RE_TIMES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(\d+(?:\.\d+)?)x\b").expect("times regex"));
static RE_DECIMAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(\d[\d,]*)\.(\d+)\b").expect("decimal regex"));

const ONES: [&str; 20] = [
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
];
const TENS: [&str; 10] = [
    "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
];

/// Cardinal words for 0..=999.
fn cardinal_words(n: usize) -> String {
    match n {
        0..=19 => ONES[n].to_string(),
        20..=99 => {
            let tens = TENS[n / 10];
            if n % 10 == 0 {
                tens.to_string()
            } else {
                format!("{tens} {}", ONES[n % 10])
            }
        }
        _ => {
            let rest = n % 100;
            if rest == 0 {
                format!("{} hundred", ONES[n / 100])
            } else {
                format!("{} hundred {}", ONES[n / 100], cardinal_words(rest))
            }
        }
    }
}

/// Ordinal words for 1..=999: the cardinal with its last word inflected.
fn ordinal_words(n: usize) -> String {
    let cardinal = cardinal_words(n);
    let (head, last) = match cardinal.rsplit_once(' ') {
        Some((h, l)) => (format!("{h} "), l.to_string()),
        None => (String::new(), cardinal),
    };
    let ord = match last.as_str() {
        "one" => "first".to_string(),
        "two" => "second".to_string(),
        "three" => "third".to_string(),
        "five" => "fifth".to_string(),
        "eight" => "eighth".to_string(),
        "nine" => "ninth".to_string(),
        "twelve" => "twelfth".to_string(),
        w if w.ends_with('y') => format!("{}ieth", &w[..w.len() - 1]),
        w => format!("{w}th"),
    };
    format!("{head}{ord}")
}

fn magnitude(suffix: &str) -> &'static str {
    match suffix.to_ascii_lowercase().as_str() {
        "k" | "thousand" => "thousand",
        "m" | "million" => "million",
        "trillion" => "trillion",
        _ => "billion",
    }
}

/// Spell each fractional digit on its own: "3.25" -> "3 point 2 5".
fn point_digits(whole: &str, frac: &str) -> String {
    let digits: Vec<String> = frac.chars().map(|c| c.to_string()).collect();
    format!("{whole} point {}", digits.join(" "))
}

/// Rewrite decimals, currency, ordinals, "k"/"M" suffixes and "x" multipliers
/// so the G2P reads them as a person would. Version numbers (`1.2.3`), plain
/// integers and "401k" are left alone.
pub fn speak_numbers(text: &str) -> String {
    // "robots.txt" is "robots dot txt", never "robots" then a sentence break.
    let text = RE_FILE.replace_all(text, " dot $1");
    let text = RE_MONEY.replace_all(&text, |c: &Captures| {
        let whole = &c[1];
        let frac = c.get(2).map(|m| m.as_str());
        let scale = c.get(3).or_else(|| c.get(4)).map(|m| magnitude(m.as_str()));
        if let Some(scale) = scale {
            let number = match frac {
                Some(f) => point_digits(whole, f),
                None => whole.to_string(),
            };
            return format!("{number} {scale} dollars");
        }
        let dollars = if whole == "1" { "dollar" } else { "dollars" };
        let cents: u32 = frac
            .map(|f| {
                let two: String = format!("{f}00").chars().take(2).collect();
                two.parse().unwrap_or(0)
            })
            .unwrap_or(0);
        match cents {
            0 => format!("{whole} {dollars}"),
            1 => format!("{whole} {dollars} 1 cent"),
            n => format!("{whole} {dollars} {n} cents"),
        }
    });
    let text = RE_ORDINAL.replace_all(&text, |c: &Captures| match c[1].parse::<usize>() {
        Ok(n) if (1..=999).contains(&n) => ordinal_words(n),
        _ => c[0].to_string(),
    });
    let text = RE_SCALE.replace_all(&text, |c: &Captures| {
        if &c[1] == "401" && &c[2] == "k" {
            return c[0].to_string();
        }
        let scale = magnitude(&c[2]);
        match c[1].split_once('.') {
            Some((whole, frac)) => format!("{} {scale}", point_digits(whole, frac)),
            None => format!("{} {scale}", &c[1]),
        }
    });
    let text = RE_TIMES.replace_all(&text, |c: &Captures| match c[1].split_once('.') {
        Some((whole, frac)) => format!("{} times", point_digits(whole, frac)),
        None => format!("{} times", &c[1]),
    });
    // Decimals last, and never inside a dotted version number like 1.2.3.
    let bytes = text.as_bytes();
    RE_DECIMAL
        .replace_all(&text, |c: &Captures| {
            let m = c.get(0).expect("whole match");
            let before_dot = m.start() > 0 && bytes[m.start() - 1] == b'.';
            let after_dot = bytes.get(m.end()) == Some(&b'.')
                && bytes.get(m.end() + 1).is_some_and(u8::is_ascii_digit);
            if before_dot || after_dot {
                m.as_str().to_string()
            } else {
                point_digits(&c[1], &c[2])
            }
        })
        .into_owned()
}

// ── shouting ───────────────────────────────────────────────────────────────

static RE_SHOUT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b[A-Z]{3,}\b").expect("shout regex"));

/// All-caps words that really are initialisms and must keep their spelling.
const SHOUT_KEEP: &[&str] = &[
    "cpa", "cpl", "dau", "mau", "wau", "nps", "csat", "sla", "gdp", "usd", "eur", "gbp", "cad",
    "aud", "nyc", "uae", "nasa", "gpt", "usa", "seo", "uuid", "cli", "ide", "faq", "ceo", "cto",
    "cfo", "coo", "kpi", "okr", "crm", "erp", "roi", "mrr", "arr", "ltv", "cac", "api", "url",
];

/// misaki tags an all-caps word as a proper noun and spells it letter by
/// letter ("LEADS" -> "L-E-A-D-S"), although "leads" is a plain word. Lowercase
/// an all-caps word of three or more letters when it is an ordinary dictionary
/// word and not a known initialism. `is_word` asks the dictionary.
pub fn calm_shouting(text: &str, is_word: impl Fn(&str) -> bool) -> String {
    RE_SHOUT
        .replace_all(text, |c: &Captures| {
            let lower = c[0].to_ascii_lowercase();
            let keep = SHOUT_KEEP.contains(&lower.as_str())
                || ACRONYMS.contains(&lower.as_str())
                || !is_word(&lower);
            if keep {
                c[0].to_string()
            } else {
                lower
            }
        })
        .into_owned()
}

/// Resolve a heteronym from its neighbours.
///
/// `words` are the sentence's words already lowercased and stripped of
/// surrounding punctuation (apostrophes kept); `i` is the word to resolve.
/// Returns the override IPA only when the context decides the reading;
/// `None` leaves the word to misaki's own (single) reading.
pub fn resolve_heteronym(words: &[String], breaks: &[bool], i: usize) -> Option<&'static str> {
    let word = words.get(i)?.as_str();
    let (_, senses) = HETERONYMS.iter().find(|(w, _)| *w == word)?;
    // Context stops at punctuation: "Wait a minute, changes ..." must not read
    // "changes" as the next word of "minute".
    let broken = |at: usize| breaks.get(at).copied().unwrap_or(false);
    let prev = i
        .checked_sub(1)
        .filter(|p| !broken(*p))
        .map(|p| words[p].as_str());
    let next = if broken(i) {
        None
    } else {
        words.get(i + 1).map(String::as_str)
    };
    let numeral = |w: &str| {
        w.chars().next().is_some_and(|c| c.is_ascii_digit())
            || matches!(
                w,
                "one"
                    | "two"
                    | "three"
                    | "four"
                    | "five"
                    | "six"
                    | "seven"
                    | "eight"
                    | "nine"
                    | "ten"
                    | "half"
                    | "quarter"
            )
    };
    for s in senses.iter() {
        if prev.is_some_and(|p| s.blocked_prev.contains(&p)) {
            continue;
        }
        if s.not_numeral_prev && prev.is_some_and(numeral) {
            continue;
        }
        if next.is_some_and(|n| s.not_next.contains(&n)) {
            continue;
        }
        if let Some(p) = prev {
            if s.prev.contains(&p) {
                let ok = if !s.prev_needs_next.is_empty() {
                    next.is_some_and(|n| s.prev_needs_next.contains(&n))
                } else if p == "to" {
                    next.is_some_and(|n| TO_OBJECT_NEXT.contains(&n))
                } else {
                    true
                };
                if ok {
                    return Some(s.ipa);
                }
            }
        }
        if let Some(n) = next {
            if s.next.contains(&n) {
                return Some(s.ipa);
            }
        }
        if !s.anywhere.is_empty() && words.iter().any(|w| s.anywhere.contains(&w.as_str())) {
            return Some(s.ipa);
        }
        if s.imperative && i == 0 {
            if let Some(n) = next {
                if IMPERATIVE_OBJECT_NEXT.contains(&n) {
                    return Some(s.ipa);
                }
            }
        }
    }
    None
}

/// Kokoro IPA for the spoken name of a letter or digit.
fn letter_ipa(c: char) -> Option<&'static str> {
    Some(match c.to_ascii_lowercase() {
        'a' => "ˌeɪ",
        'b' => "bˌiː",
        'c' => "sˌiː",
        'd' => "dˌiː",
        'e' => "ˌiː",
        'f' => "ˌɛf",
        'g' => "dʒˌiː",
        'h' => "ˌeɪtʃ",
        'i' => "ˌaɪ",
        'j' => "dʒˌeɪ",
        'k' => "kˌeɪ",
        'l' => "ˌɛl",
        'm' => "ˌɛm",
        'n' => "ˌɛn",
        'o' => "ˌəʊ",
        'p' => "pˌiː",
        'q' => "kjˌuː",
        'r' => "ˌɑː",
        's' => "ˌɛs",
        't' => "tˌiː",
        'u' => "jˌuː",
        'v' => "vˌiː",
        'w' => "dˈʌbəljˌuː",
        'x' => "ˌɛks",
        'y' => "wˌaɪ",
        'z' => "zˌɛd",
        '2' => "tˌuː",
        _ => return None,
    })
}

/// Spell an acronym letter by letter, primary stress on the last letter (the
/// convention the hand-written entries follow: `ˌeɪpˌiːˈaɪ`). A trailing
/// `plural` appends a /z/ to the final letter instead of spelling an "s".
pub fn acronym_ipa(letters: &str, plural: bool) -> Option<String> {
    let mut parts: Vec<String> = letters
        .chars()
        .map(|c| letter_ipa(c).map(str::to_string))
        .collect::<Option<_>>()?;
    let last = parts.last_mut()?;
    if !last.contains('ˈ') {
        *last = last.replacen('ˌ', "ˈ", 1);
    }
    if plural {
        last.push('z');
    }
    Some(parts.concat())
}

/// Acronyms said letter by letter. A trailing "s" in the surface form is
/// handled by [`lexicon_pairs`] (KPIs, OKRs, CTAs, URLs, APIs).
const ACRONYMS: &[&str] = &[
    "roi", "arr", "mrr", "kpi", "crm", "cta", "ctr", "utm", "ltv", "cac", "sem", "ppc", "cpc",
    "cpm", "ai", "ui", "ux", "sdk", "cms", "sso", "mvp", "faq", "pdf", "csv", "html", "css",
    "http", "https", "sql", "ssh", "dns", "vpn", "ide", "aws", "gcp", "tts", "stt", "llm", "erp",
    "qa", "ceo", "cto", "cfo", "coo", "vp", "okr", "b2b", "b2c", "url", "api", "xml", "png", "yml",
];

/// Acronyms people pluralise ("our KPIs", "three CTAs").
const PLURAL_ACRONYMS: &[&str] = &[
    "kpi", "okr", "cta", "url", "api", "roi", "sdk", "faq", "pdf", "csv", "ceo", "cto", "cfo",
    "mvp", "ctr", "png", "xml",
];

/// Product and analytics vocabulary misaki spells out or mis-stresses.
const BUSINESS_WORDS: &[(&str, &str)] = &[
    // Kokoro with the stressed /lˈiːdz/ is heard as "lades"/"lads" by two
    // independent recognizers on most synthetic voice runs (4 of 10 correct);
    // the unstressed form is heard correctly 10 of 10.
    ("leads", "liːdz"),
    ("signup", "sˈaɪnʌp"),
    ("signups", "sˈaɪnʌps"),
    ("pageview", "pˈeɪdʒvjuː"),
    ("pageviews", "pˈeɪdʒvjuːz"),
    ("webhook", "wˈɛbhʊk"),
    ("webhooks", "wˈɛbhʊks"),
    ("frontend", "fɹˈʌntɛnd"),
    ("shopify", "ʃˈɒpɪfaɪ"),
    ("oauth", "ˈəʊɔːθ"),
    ("adwords", "ˈadwɜːdz"),
    ("arpu", "ˈɑːpuː"),
    ("txt", "tˈɛkst"),
    ("json", "dʒˈeɪsən"),
    ("jpg", "dʒˈeɪpɛɡ"),
    ("yaml", "jˈaməl"),
    ("saas", "sˈas"),
    ("paas", "pˈas"),
];

/// Every table entry as `(surface, ipa)` pairs for `PronunciationLexicon`.
pub fn lexicon_pairs() -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for acro in ACRONYMS {
        if let Some(ipa) = acronym_ipa(acro, false) {
            out.push(((*acro).to_string(), ipa));
        }
        if PLURAL_ACRONYMS.contains(acro) {
            if let Some(ipa) = acronym_ipa(acro, true) {
                out.push((format!("{acro}s"), ipa));
            }
        }
    }
    for (w, ipa) in BUSINESS_WORDS {
        out.push(((*w).to_string(), (*ipa).to_string()));
    }
    out
}

/// Every IPA string this module can emit, for vocabulary validation.
#[cfg(test)]
pub fn all_ipa() -> Vec<String> {
    let mut v: Vec<String> = lexicon_pairs().into_iter().map(|(_, i)| i).collect();
    for (_, senses) in HETERONYMS {
        v.extend(senses.iter().map(|s| s.ipa.to_string()));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<String> {
        s.split_whitespace()
            .map(|t| {
                t.trim_matches(|c: char| c.is_ascii_punctuation() && c != '\'')
                    .to_lowercase()
            })
            .collect()
    }

    fn at(sentence: &str, word: &str) -> Option<&'static str> {
        let words = w(sentence);
        let breaks: Vec<bool> = sentence
            .split_whitespace()
            .map(|t| {
                t.ends_with(|c: char| matches!(c, ',' | ';' | ':' | '.' | '!' | '?' | '\u{2014}'))
            })
            .collect();
        let i = words.iter().position(|x| x == word).unwrap();
        resolve_heteronym(&words, &breaks, i)
    }

    #[test]
    fn verbs_and_nouns_are_told_apart_by_the_neighbours() {
        assert_eq!(at("you can use it", "use"), Some("jˈuːz"));
        assert_eq!(at("the use of this", "use"), None);
        assert_eq!(at("Use the dashboard", "use"), Some("jˈuːz"));
        assert_eq!(at("close the tab", "close"), Some("klˈəʊz"));
        assert_eq!(at("please close it", "close"), Some("klˈəʊz"));
        assert_eq!(at("that was a very close call", "close"), None);
        assert_eq!(at("record the call", "record"), Some("ɹɪkˈɔːd"));
        assert_eq!(at("a new record", "record"), None);
        assert_eq!(at("we present the data", "present"), Some("pɹɪzˈɛnt"));
        assert_eq!(at("a nice present", "present"), None);
        assert_eq!(at("I object", "object"), Some("əbdʒˈɛkt"));
        assert_eq!(at("this object", "object"), None);
        assert_eq!(at("to increase sales", "increase"), Some("ɪnkɹˈiːs"));
        assert_eq!(at("a big increase", "increase"), None);
        assert_eq!(at("it uses a cache", "uses"), Some("jˈuːzɪz"));
    }

    #[test]
    fn the_other_senses_need_positive_evidence() {
        assert_eq!(at("I have read it", "read"), Some("ɹˈɛd"));
        assert_eq!(at("I read it yesterday", "read"), Some("ɹˈɛd"));
        assert_eq!(at("please read the report", "read"), None);
        assert_eq!(at("the lead pipe", "lead"), Some("lˈɛd"));
        assert_eq!(at("he will lead the team", "lead"), None);
        assert_eq!(at("live data", "live"), Some("lˈaɪv"));
        assert_eq!(at("we go live", "live"), Some("lˈaɪv"));
        assert_eq!(at("I live here", "live"), None);
        assert_eq!(at("a minute detail", "minute"), Some("maɪnjˈuːt"));
        assert_eq!(at("a minute ago", "minute"), None);
        assert_eq!(at("I am content", "content"), Some("kəntˈɛnt"));
        assert_eq!(at("content marketing", "content"), None);
        assert_eq!(at("fresh produce", "produce"), Some("pɹˈɒdjuːs"));
        assert_eq!(at("produce a report", "produce"), None);
        assert_eq!(at("tear it up", "tear"), Some("tˈɛə"));
        assert_eq!(at("a tear fell", "tear"), None);
        assert_eq!(at("wind it up", "wind"), Some("wˈaɪnd"));
        assert_eq!(at("the wind blows", "wind"), None);
    }

    #[test]
    fn nouns_that_merely_start_a_sentence_are_not_read_as_verbs() {
        assert_eq!(at("Present value is rising", "present"), None);
        assert_eq!(at("Record sales were strong", "record"), None);
        assert_eq!(at("Object detection works", "object"), None);
    }

    #[test]
    fn misaki_defaults_that_were_right_stay_untouched() {
        // "to" before a non-object is a preposition, not an infinitive marker.
        assert_eq!(at("revenue rose to record highs", "record"), None);
        assert_eq!(at("from January to present", "present"), None);
        assert_eq!(at("switch to project settings", "project"), None);
        assert_eq!(
            at("we want to increase sales", "increase"),
            Some("ɪnkɹˈiːs")
        );
        assert_eq!(at("we want to record the call", "record"), Some("ɹɪkˈɔːd"));
        // Past-tense cues must be about this verb, not anywhere in the sentence.
        assert_eq!(at("Read the summary before the meeting", "read"), None);
        assert_eq!(at("read the email I sent earlier", "read"), None);
        assert_eq!(at("she has read access", "read"), None);
        assert_eq!(at("please read it yesterday", "read"), None);
        assert_eq!(at("I read the report yesterday", "read"), Some("ɹˈɛd"));
        assert_eq!(at("she has read the report", "read"), Some("ɹˈɛd"));
        // Content as a noun phrase head.
        assert_eq!(at("this is content marketing", "content"), None);
        assert_eq!(at("she is content with it", "content"), Some("kəntˈɛnt"));
        // Numbers before "minute" mean the unit.
        assert_eq!(at("a 2 minute difference", "minute"), None);
        assert_eq!(at("a minute difference", "minute"), Some("maɪnjˈuːt"));
        // Punctuation ends the context.
        assert_eq!(at("Wait a minute, changes are coming", "minute"), None);
        assert_eq!(at("To record, press the button", "record"), None);
    }

    #[test]
    fn shouted_ordinary_words_are_lowercased_but_initialisms_are_kept() {
        let dict = |w: &str| matches!(w, "leads" | "new" | "roi" | "cpa" | "free" | "the");
        assert_eq!(
            calm_shouting("NEW LEADS and FREE trials", dict),
            "new leads and free trials"
        );
        assert_eq!(
            calm_shouting("check the ROI and CPA", dict),
            "check the ROI and CPA"
        );
        assert_eq!(calm_shouting("the XYZ plan", dict), "the XYZ plan");
        assert_eq!(calm_shouting("Leads and LeadS", dict), "Leads and LeadS");
        assert_eq!(calm_shouting("AB test", dict), "AB test");
    }

    #[test]
    fn leads_is_not_a_heteronym_and_is_left_alone() {
        // misaki already says /liːdz/ for "leads" (silver dictionary).
        assert_eq!(at("the board gives a few leads", "leads"), None);
    }

    #[test]
    fn acronyms_are_spelled_with_stress_on_the_last_letter() {
        assert_eq!(acronym_ipa("api", false).as_deref(), Some("ˌeɪpˌiːˈaɪ"));
        assert_eq!(acronym_ipa("roi", false).as_deref(), Some("ˌɑːˌəʊˈaɪ"));
        assert_eq!(acronym_ipa("kpi", true).as_deref(), Some("kˌeɪpˌiːˈaɪz"));
        assert_eq!(acronym_ipa("b2b", false).as_deref(), Some("bˌiːtˌuːbˈiː"));
        assert!(acronym_ipa("a-b", false).is_none());
    }

    #[test]
    fn numbers_are_rewritten_into_words_misaki_reads_correctly() {
        let cases: &[(&str, &str)] = &[
            ("churn is 3.2% now", "churn is 3 point 2% now"),
            ("a 24.5% rate", "a 24 point 5% rate"),
            ("cost $42.50", "cost 42 dollars 50 cents"),
            ("cost $42.5", "cost 42 dollars 50 cents"),
            ("cost $29.00", "cost 29 dollars"),
            ("cost $1.50", "cost 1 dollar 50 cents"),
            ("cost $1.01", "cost 1 dollar 1 cent"),
            ("cost $1", "cost 1 dollar"),
            ("$1,250 spent", "1,250 dollars spent"),
            ("raised $1.2M", "raised 1 point 2 million dollars"),
            ("raised $1.2bn", "raised 1 point 2 billion dollars"),
            ("raised $1.5 million", "raised 1 point 5 million dollars"),
            ("raised $3 billion", "raised 3 billion dollars"),
            ("a $5k budget", "a 5 thousand dollars budget"),
            ("revenue of 1.2M", "revenue of 1 point 2 million"),
            ("about 1.2k views", "about 1 point 2 thousand views"),
            ("a 2k budget", "a 2 thousand budget"),
            ("my 401k plan", "my 401k plan"),
            ("the 3rd and the 22nd", "the third and the twenty second"),
            ("the 95th percentile", "the ninety fifth percentile"),
            ("the 100th user", "the one hundredth user"),
            ("the 120th user", "the one hundred twentieth user"),
            ("up 1.5x", "up 1 point 5 times"),
            ("92% of 1250 users", "92% of 1250 users"),
            ("version 1.2.3 shipped", "version 1.2.3 shipped"),
            ("see robots.txt now", "see robots dot txt now"),
            ("a data.json file", "a data dot json file"),
            ("end of sentence.", "end of sentence."),
        ];
        for (input, want) in cases {
            assert_eq!(speak_numbers(input), *want, "input: {input}");
        }
    }

    #[test]
    fn ordinal_words_cover_the_irregular_endings() {
        for (n, want) in [
            (1, "first"),
            (2, "second"),
            (3, "third"),
            (5, "fifth"),
            (8, "eighth"),
            (9, "ninth"),
            (12, "twelfth"),
            (20, "twentieth"),
            (21, "twenty first"),
            (40, "fortieth"),
            (99, "ninety ninth"),
            (100, "one hundredth"),
            (101, "one hundred first"),
        ] {
            assert_eq!(ordinal_words(n), want);
        }
    }

    #[test]
    fn tables_have_no_duplicate_keys() {
        let mut seen = std::collections::HashSet::new();
        for (w, _) in HETERONYMS {
            assert!(seen.insert(*w), "duplicate heteronym {w}");
        }
        let mut surfaces = std::collections::HashSet::new();
        for (s, _) in lexicon_pairs() {
            assert!(surfaces.insert(s.clone()), "duplicate lexicon surface {s}");
        }
    }
}
