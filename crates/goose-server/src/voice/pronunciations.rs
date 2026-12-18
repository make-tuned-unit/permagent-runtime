//! Data-driven pronunciation fixes for words misaki's English G2P gets wrong.
//!
//! misaki-rs has no espeak fallback. Noun/verb pairs ("use", "record") were
//! tried with context rules and REMOVED: on ordinary business sentences the
//! rules misfired more often than misaki's single reading was wrong. A word
//! only belongs here with recognizer evidence that Kokoro garbles it. This
//! module holds
//!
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
        r"([$£€])(\d{1,3}(?:,\d{3})+|\d+)(?:\.(\d+))?(?:\s(?i:thousand|million|billion|trillion)\b|(?i:mm|bn|k|m|b)\b)?",
    )
    .expect("money regex")
});
// Lowercase "k" only: "2k budget" is thousand, "4K video" and "401k" are not.
static RE_SCALE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(\d+(?:\.\d+)?)(k|M|B|bn|BN)\b").expect("scale regex"));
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
            if n.is_multiple_of(10) {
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
        w if w.strip_suffix('y').is_some() => {
            format!("{}ieth", w.strip_suffix('y').unwrap_or(w))
        }
        w => format!("{w}th"),
    };
    format!("{head}{ord}")
}

fn magnitude(suffix: &str) -> &'static str {
    match suffix.to_ascii_lowercase().as_str() {
        "k" | "thousand" => "thousand",
        "m" | "mm" | "million" => "million",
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
        let (major, minor) = match &c[1] {
            "£" => ("pounds", "pence"),
            "€" => ("euros", "cents"),
            _ => ("dollars", "cents"),
        };
        let whole = &c[2];
        let frac = c.get(3).map(|m| m.as_str());
        // The scale word is whatever followed the number, if anything.
        let full = c.get(0).map_or("", |m| m.as_str());
        let offset = c[1].len() + c[2].len() + frac.map_or(0, |f| f.len() + 1);
        let tail = full.get(offset..).unwrap_or("").trim();
        if !tail.is_empty() {
            let scale = magnitude(tail);
            let number = match frac {
                Some(f) => point_digits(whole, f),
                None => whole.to_string(),
            };
            return format!("{number} {scale} {major}");
        }
        let cents: u32 = frac
            .map(|f| {
                let two: String = format!("{f}00").chars().take(2).collect();
                two.parse().unwrap_or(0)
            })
            .unwrap_or(0);
        let major_word = if whole == "1" {
            major.trim_end_matches('s')
        } else {
            major
        };
        let minor_word = match (cents, minor) {
            (1, "pence") => "penny",
            (1, m) => m.trim_end_matches('s'),
            (_, m) => m,
        };
        match (whole.trim_start_matches('0').is_empty(), cents) {
            (true, 0) => format!("0 {major}"),
            (true, 1) if minor == "pence" => "1 penny".to_string(),
            (true, n) => format!("{n} {minor_word}"),
            (false, 0) => format!("{whole} {major_word}"),
            (false, n) => format!("{whole} {major_word} {n} {minor_word}"),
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
    lexicon_pairs().into_iter().map(|(_, i)| i).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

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
            ("cost $0.99", "cost 99 cents"),
            ("cost £0.01", "cost 1 penny"),
            ("cost £1.01", "cost 1 pound 1 penny"),
            ("cost £2.05", "cost 2 pounds 5 pence"),
            (
                "Revenue was $5,000, up 10%.",
                "Revenue was 5,000 dollars, up 10%.",
            ),
            ("$5, which", "5 dollars, which"),
            ("a $1,234,567 deal", "a 1,234,567 dollars deal"),
            ("cost $0.01", "cost 1 cent"),
            ("raised $2.5 Million", "raised 2 point 5 million dollars"),
            ("raised $10MM", "raised 10 million dollars"),
            ("cost £3.50", "cost 3 pounds 50 pence"),
            ("cost €1", "cost 1 euro"),
            ("cost €2 million", "cost 2 million euros"),
            ("a 4K video", "a 4K video"),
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
        let mut surfaces = std::collections::HashSet::new();
        for (s, _) in lexicon_pairs() {
            assert!(surfaces.insert(s.clone()), "duplicate lexicon surface {s}");
        }
    }
}
