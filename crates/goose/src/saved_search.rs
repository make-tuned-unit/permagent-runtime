//! Shared text matching and ranking for "find what the user saved".
//!
//! Used by the project-notes tools and by `find_saved`. Everything here is
//! pure (no I/O, no clock reads except through the `now` argument) so the
//! ranking is tested directly.

use chrono::{DateTime, Utc};

/// Words that carry no search signal in a spoken request such as "find that
/// note I saved about the plumber".
const STOPWORDS: &[&str] = &[
    "a", "an", "the", "of", "and", "or", "to", "in", "on", "for", "my", "me", "i", "it", "is",
    "that", "this", "about", "with", "from", "note", "notes", "saved", "save", "find", "what",
    "was", "were", "did", "do", "you", "have", "has", "any", "some", "latest", "newest", "recent",
];

/// Longest query, in characters, that is searched.
pub const MAX_QUERY_CHARS: usize = 256;
/// Most distinct terms a search matches on.
pub const MAX_TERMS: usize = 12;

/// Lower-cased search terms of a query: alphanumeric runs of two or more
/// characters, stopwords removed, duplicates dropped. If every word is a
/// stopword the raw words are kept so a query is never silently emptied.
pub fn search_terms(query: &str) -> Vec<String> {
    // A model (or a pasted transcript) can hand over a paragraph. Cap what the
    // scan has to match: the first MAX_QUERY_CHARS characters, at most
    // MAX_TERMS distinct terms.
    let query: String = query.chars().take(MAX_QUERY_CHARS).collect();
    let words: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|w| w.chars().count() >= 2)
        .collect();
    let mut out: Vec<String> = Vec::new();
    for w in words.iter().filter(|w| !STOPWORDS.contains(&w.as_str())) {
        if !out.contains(w) {
            out.push(w.clone());
        }
    }
    if out.is_empty() {
        for w in words {
            if !out.contains(&w) {
                out.push(w);
            }
        }
    }
    out.truncate(MAX_TERMS);
    out
}

/// Relevance in `0.0..=1.0`: the fraction of `terms` found in the title or the
/// body, with a title hit counting double. Zero terms or zero hits give 0.
pub fn relevance(terms: &[String], title: &str, body: &str) -> f64 {
    if terms.is_empty() {
        return 0.0;
    }
    let title = title.to_lowercase();
    let body = body.to_lowercase();
    let mut got = 0.0;
    for t in terms {
        if title.contains(t.as_str()) {
            got += 2.0;
        } else if body.contains(t.as_str()) {
            got += 1.0;
        }
    }
    (got / (2.0 * terms.len() as f64)).min(1.0)
}

/// Recency in `0.0..=1.0`: 1.0 now, 0.5 at two weeks, and so on. A future
/// timestamp counts as "now"; an unparseable one scores 0.0.
pub fn recency(when: &str, now: DateTime<Utc>) -> f64 {
    let Ok(parsed) = DateTime::parse_from_rfc3339(when) else {
        return 0.0;
    };
    let days = (now - parsed.with_timezone(&Utc)).num_seconds() as f64 / 86_400.0;
    0.5f64.powf(days.max(0.0) / 14.0)
}

/// Final rank: relevance dominates, recency breaks ties and nudges.
pub fn blended(relevance: f64, recency: f64) -> f64 {
    relevance * 0.7 + recency * 0.3
}

/// First `max` characters of `text`, one line, with an ellipsis if cut.
pub fn excerpt(text: &str, max: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = flat.chars();
    let head: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terms_drop_stopwords_and_duplicates() {
        assert_eq!(
            search_terms("find that note I saved about the Plumber plumber"),
            vec!["plumber"]
        );
    }

    #[test]
    fn a_query_of_only_stopwords_is_not_emptied() {
        assert_eq!(
            search_terms("the newest note"),
            vec!["the", "newest", "note"]
        );
    }

    #[test]
    fn a_long_query_is_cut_to_a_bounded_number_of_terms() {
        let long: String = (0..400).map(|i| format!("word{i} ")).collect();
        let terms = search_terms(&long);
        assert_eq!(terms.len(), MAX_TERMS);
        // The text past the character cap is never looked at.
        let tail = format!("{}zebraquux", "a ".repeat(MAX_QUERY_CHARS));
        assert!(!search_terms(&tail).contains(&"zebraquux".to_string()));
    }

    #[test]
    fn a_title_hit_outranks_a_body_hit() {
        let t = vec!["plumber".to_string()];
        assert!(relevance(&t, "Plumber quote", "x") > relevance(&t, "Quote", "the plumber"));
        assert_eq!(relevance(&t, "Quote", "nothing"), 0.0);
    }

    #[test]
    fn recency_halves_every_two_weeks() {
        let now = DateTime::parse_from_rfc3339("2026-11-25T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert!((recency("2026-11-25T00:00:00Z", now) - 1.0).abs() < 1e-9);
        assert!((recency("2026-11-11T00:00:00Z", now) - 0.5).abs() < 1e-6);
        assert_eq!(recency("garbage", now), 0.0);
    }

    #[test]
    fn excerpt_flattens_and_cuts() {
        assert_eq!(excerpt("a\n\nb   c", 10), "a b c");
        assert_eq!(excerpt("abcdef", 3), "abc…");
    }
}
