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

/// Plural-noun starters: "the uses of", "many records".
const PLURAL_PREV: &[&str] = &[
    "the", "these", "those", "many", "some", "several", "various", "other", "all", "two", "three",
    "new", "any", "both", "their", "our", "my", "your", "his", "her", "no", "few", "more", "most",
    "of", "its",
];

/// Words that follow an imperative verb at the start of a sentence ("Use the
/// ...", "Record this ..."). Requiring one of these keeps "Present value" and
/// "Record sales" (nouns) out of the rule.
const IMPERATIVE_OBJECT_NEXT: &[&str] = &[
    "the", "a", "an", "this", "that", "it", "them", "these", "those", "my", "our", "your", "all",
    "me", "us", "each", "every", "any", "some", "its", "their", "his", "her",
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
}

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

const fn noun_plural(ipa: &'static str) -> Sense {
    sense(ipa, PLURAL_PREV, &[])
}

/// word → senses, tried in order; the first sense whose context matches wins.
/// A word that matches no sense is left to misaki.
///
/// For every noun/verb pair the stress moves: "RECord" (noun) vs "reCORD"
/// (verb); the IPA below carries that stress so Kokoro says it the right way.
const HETERONYMS: &[(&str, &[Sense])] = &[
    // ── "use": noun /juːs/, verb /juːz/ ──
    ("use", &[verb("jˈuːz"), noun("jˈuːs")]),
    ("uses", &[verb3("jˈuːzɪz"), noun_plural("jˈuːsɪz")]),
    // ── "close": verb /kləʊz/, adjective/adverb /kləʊs/ ──
    (
        "close",
        &[
            verb("klˈəʊz"),
            sense(
                "klˈəʊs",
                &[
                    "very", "so", "too", "quite", "pretty", "fairly", "really", "how",
                ],
                &[
                    "to",
                    "enough",
                    "call",
                    "calls",
                    "race",
                    "friend",
                    "friends",
                    "relationship",
                ],
            ),
        ],
    ),
    // ── "record": noun /ˈrɛkɔːd/, verb /rɪˈkɔːd/ ──
    ("record", &[verb("ɹɪkˈɔːd"), noun("ɹˈɛkɔːd")]),
    ("records", &[verb3("ɹɪkˈɔːdz"), noun_plural("ɹˈɛkɔːdz")]),
    // ── "present": noun/adjective /ˈprɛzənt/, verb /prɪˈzɛnt/ ──
    ("present", &[verb("pɹɪzˈɛnt"), noun("pɹˈɛzənt")]),
    ("presents", &[verb3("pɹɪzˈɛnts"), noun_plural("pɹˈɛzənts")]),
    // ── "object": noun /ˈɒbdʒɛkt/, verb /əbˈdʒɛkt/ ──
    (
        "object",
        &[
            sense(
                "əbdʒˈɛkt",
                &[
                    "to", "will", "would", "can", "i", "we", "they", "you", "not",
                ],
                &[],
            ),
            noun("ˈɒbdʒɛkt"),
        ],
    ),
    ("objects", &[verb3("əbdʒˈɛkts"), noun_plural("ˈɒbdʒɛkts")]),
    // ── "project": noun /ˈprɒdʒɛkt/, verb /prəˈdʒɛkt/ ──
    (
        "project",
        &[sense("pɹədʒˈɛkt", VERB_PREV, &[]), noun("pɹˈɒdʒɛkt")],
    ),
    (
        "projects",
        &[verb3("pɹədʒˈɛkts"), noun_plural("pɹˈɒdʒɛkts")],
    ),
    // ── "increase" / "decrease" ──
    ("increase", &[verb("ɪnkɹˈiːs"), noun("ˈɪŋkɹiːs")]),
    (
        "increases",
        &[verb3("ɪnkɹˈiːsɪz"), noun_plural("ˈɪŋkɹiːsɪz")],
    ),
    ("decrease", &[verb("dɪkɹˈiːs"), noun("dˈiːkɹiːs")]),
    (
        "decreases",
        &[verb3("dɪkɹˈiːsɪz"), noun_plural("dˈiːkɹiːsɪz")],
    ),
    // ── other stress-shifting pairs ──
    (
        "contract",
        &[sense("kəntɹˈakt", VERB_PREV, &[]), noun("kˈɒntɹakt")],
    ),
    (
        "progress",
        &[sense("pɹəɡɹˈɛs", VERB_PREV, &[]), noun("pɹˈəʊɡɹɛs")],
    ),
    (
        "permit",
        &[sense("pəmˈɪt", VERB_PREV, &[]), noun("pˈɜːmɪt")],
    ),
    (
        "conduct",
        &[sense("kəndˈʌkt", VERB_PREV, &[]), noun("kˈɒndʌkt")],
    ),
    (
        "subject",
        &[sense("səbdʒˈɛkt", VERB_PREV, &[]), noun("sˈʌbdʒɛkt")],
    ),
    ("import", &[verb("ɪmpˈɔːt"), noun("ˈɪmpɔːt")]),
    ("export", &[verb("ɛkspˈɔːt"), noun("ˈɛkspɔːt")]),
    ("transfer", &[verb("tɹɑːnsfˈɜː"), noun("tɹˈɑːnsfɜː")]),
    ("upgrade", &[verb("ʌpɡɹˈeɪd"), noun("ˈʌpɡɹeɪd")]),
    ("update", &[verb("ʌpdˈeɪt"), noun("ˈʌpdeɪt")]),
    ("reject", &[verb("ɹɪdʒˈɛkt"), noun("ɹˈiːdʒɛkt")]),
    ("refund", &[verb("ɹɪfˈʌnd"), noun("ɹˈiːfʌnd")]),
    (
        "survey",
        &[sense("səvˈeɪ", VERB_PREV, &[]), noun("sˈɜːveɪ")],
    ),
    // ── verb "-ate" vs noun/adjective "-ət" ──
    ("separate", &[verb("sˈɛpəɹˌeɪt"), noun("sˈɛpəɹət")]),
    ("estimate", &[verb("ˈɛstɪmˌeɪt"), noun("ˈɛstɪmət")]),
    ("duplicate", &[verb("djˈuːplɪkˌeɪt"), noun("djˈuːplɪkət")]),
    ("aggregate", &[verb("ˈaɡɹɪɡˌeɪt"), noun("ˈaɡɹɪɡət")]),
    ("delegate", &[verb("dˈɛlɪɡˌeɪt"), noun("dˈɛlɪɡət")]),
    // ── "read": past tense /rɛd/ (misaki always says /riːd/) ──
    (
        "read",
        &[Sense {
            ipa: "ɹˈɛd",
            prev: &[
                "had",
                "has",
                "have",
                "hadn't",
                "hasn't",
                "haven't",
                "already",
                "previously",
            ],
            next: &[],
            anywhere: &[
                "yesterday",
                "earlier",
                "ago",
                "already",
                "previously",
                "before",
            ],
            imperative: false,
        }],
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
        &[sense(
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
        )],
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
        &[sense(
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
        )],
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
    Regex::new(r"\$(\d[\d,]*)(?:\.(\d{1,2}))?([kKmMbB])?\b").expect("money regex")
});
static RE_SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(\d+(?:\.\d+)?)[kK]\b").expect("k regex"));
static RE_ORDINAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(\d{1,2})(?:st|nd|rd|th)\b").expect("ordinal regex"));
static RE_TIMES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(\d+(?:\.\d+)?)x\b").expect("times regex"));
static RE_DECIMAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(\d[\d,]*)\.(\d+)\b").expect("decimal regex"));

const ORDINALS: [&str; 31] = [
    "first",
    "second",
    "third",
    "fourth",
    "fifth",
    "sixth",
    "seventh",
    "eighth",
    "ninth",
    "tenth",
    "eleventh",
    "twelfth",
    "thirteenth",
    "fourteenth",
    "fifteenth",
    "sixteenth",
    "seventeenth",
    "eighteenth",
    "nineteenth",
    "twentieth",
    "twenty first",
    "twenty second",
    "twenty third",
    "twenty fourth",
    "twenty fifth",
    "twenty sixth",
    "twenty seventh",
    "twenty eighth",
    "twenty ninth",
    "thirtieth",
    "thirty first",
];

/// "5" -> "5"; "05" -> "oh 5" is not needed here: cents are read as a number.
fn magnitude(suffix: &str) -> &'static str {
    match suffix.to_ascii_lowercase().as_str() {
        "k" => "thousand",
        "m" => "million",
        _ => "billion",
    }
}

/// Spell each fractional digit on its own: "3.25" -> "3 point 2 5".
fn point_digits(whole: &str, frac: &str) -> String {
    let digits: Vec<String> = frac.chars().map(|c| c.to_string()).collect();
    format!("{whole} point {}", digits.join(" "))
}

/// Rewrite decimals, currency, ordinals, "k" suffixes and "x" multipliers so
/// the G2P reads them as a person would. Version numbers (`1.2.3`) and plain
/// integers are left alone.
pub fn speak_numbers(text: &str) -> String {
    // "robots.txt" is "robots dot txt", never "robots" then a sentence break.
    let text = RE_FILE.replace_all(text, " dot $1");
    let text = RE_MONEY.replace_all(&text, |c: &Captures| {
        let whole = &c[1];
        let scale = c.get(3).map(|m| format!(" {}", magnitude(m.as_str())));
        match (c.get(2), scale) {
            (Some(frac), Some(scale)) => {
                format!("{}{scale} dollars", point_digits(whole, frac.as_str()))
            }
            (None, Some(scale)) => format!("{whole}{scale} dollars"),
            (Some(cents), None) => {
                let cents = if cents.as_str().len() == 1 {
                    format!("{}0", cents.as_str())
                } else {
                    cents.as_str().to_string()
                };
                format!("{whole} dollars {cents} cents")
            }
            (None, None) if whole == "1" => "1 dollar".to_string(),
            (None, None) => format!("{whole} dollars"),
        }
    });
    let text = RE_ORDINAL.replace_all(&text, |c: &Captures| match c[1].parse::<usize>() {
        Ok(n) if (1..=31).contains(&n) => ORDINALS[n - 1].to_string(),
        _ => c[0].to_string(),
    });
    let text = RE_SUFFIX.replace_all(&text, |c: &Captures| match c[1].split_once('.') {
        Some((whole, frac)) => format!("{} thousand", point_digits(whole, frac)),
        None => format!("{} thousand", &c[1]),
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

/// Resolve a heteronym from its neighbours.
///
/// `words` are the sentence's words already lowercased and stripped of
/// surrounding punctuation (apostrophes kept); `i` is the word to resolve.
/// Returns the override IPA only when the context decides the reading;
/// `None` leaves the word to misaki's own (single) reading.
pub fn resolve_heteronym(words: &[String], i: usize) -> Option<&'static str> {
    let word = words.get(i)?.as_str();
    let (_, senses) = HETERONYMS.iter().find(|(w, _)| *w == word)?;
    let prev = i.checked_sub(1).map(|p| words[p].as_str());
    let next = words.get(i + 1).map(String::as_str);
    for s in senses.iter() {
        if let Some(p) = prev {
            if s.prev.contains(&p) {
                return Some(s.ipa);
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
        let i = words.iter().position(|x| x == word).unwrap();
        resolve_heteronym(&words, i)
    }

    #[test]
    fn verbs_and_nouns_are_told_apart_by_the_neighbours() {
        assert_eq!(at("you can use it", "use"), Some("jˈuːz"));
        assert_eq!(at("the use of this", "use"), Some("jˈuːs"));
        assert_eq!(at("Use the dashboard", "use"), Some("jˈuːz"));
        assert_eq!(at("close the tab", "close"), Some("klˈəʊz"));
        assert_eq!(at("please close it", "close"), Some("klˈəʊz"));
        assert_eq!(at("that was a very close call", "close"), Some("klˈəʊs"));
        assert_eq!(at("record the call", "record"), Some("ɹɪkˈɔːd"));
        assert_eq!(at("a new record", "record"), Some("ɹˈɛkɔːd"));
        assert_eq!(at("we present the data", "present"), Some("pɹɪzˈɛnt"));
        assert_eq!(at("a nice present", "present"), None);
        assert_eq!(at("I object", "object"), Some("əbdʒˈɛkt"));
        assert_eq!(at("this object", "object"), Some("ˈɒbdʒɛkt"));
        assert_eq!(at("to increase sales", "increase"), Some("ɪnkɹˈiːs"));
        assert_eq!(at("a big increase", "increase"), Some("ˈɪŋkɹiːs"));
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
        assert_eq!(
            speak_numbers("churn is 3.2% now"),
            "churn is 3 point 2% now"
        );
        assert_eq!(speak_numbers("a 24.5% rate"), "a 24 point 5% rate");
        assert_eq!(speak_numbers("cost $42.50"), "cost 42 dollars 50 cents");
        assert_eq!(speak_numbers("cost $42.5"), "cost 42 dollars 50 cents");
        assert_eq!(speak_numbers("$1,250 spent"), "1,250 dollars spent");
        assert_eq!(speak_numbers("$1 only"), "1 dollar only");
        assert_eq!(
            speak_numbers("raised $1.2M"),
            "raised 1 point 2 million dollars"
        );
        assert_eq!(
            speak_numbers("the 3rd and the 22nd"),
            "the third and the twenty second"
        );
        assert_eq!(
            speak_numbers("about 1.2k views"),
            "about 1 point 2 thousand views"
        );
        assert_eq!(speak_numbers("a 2k budget"), "a 2 thousand budget");
        assert_eq!(speak_numbers("up 1.5x"), "up 1 point 5 times");
        assert_eq!(speak_numbers("92% of 1250 users"), "92% of 1250 users");
        assert_eq!(
            speak_numbers("version 1.2.3 shipped"),
            "version 1.2.3 shipped"
        );
        assert_eq!(speak_numbers("the 99th percentile"), "the 99th percentile");
        assert_eq!(
            speak_numbers("see robots.txt now"),
            "see robots dot txt now"
        );
        assert_eq!(speak_numbers("a data.json file"), "a data dot json file");
        assert_eq!(speak_numbers("end of sentence."), "end of sentence.");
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
