//! An index returns descriptive data and opaque handles. Only a numbered choice
//! from the last list in this chat may become a media_request.
use super::local::MediaCall;
use anyhow::{ensure, Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::sync::LazyLock;

pub(super) const TOOL: &str = "media_search_releases";
pub(super) const CHOOSE: &str =
    "Search for releases in this conversation, then reply “Request option 1” with the number you want.";
const MAX_CHOICES: usize = 8;

static SEARCH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ix)\b(?:search|find|look\s+up|list|show|browse|check)\b.{0,120}\b(?:torrents?|release\s+(?:index|indexes|indices)|release\s+candidates?|releases?\s+(?:of|for)|releases?\s*$|movie\s+releases?|tv\s+releases?)\b|\b(?:torrent|media)\s+(?:search|index)\b").unwrap()
});
static SOFTWARE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:github|gitlab|cargo|npm|packages?|software|firmware|changelogs?|versions?|commits?|kernel|repositories|repository)\b").unwrap()
});
static MEDIA_LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bmagnet:|\.torrent\b").unwrap());
static SELECTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ix)^(?:/media\s+)?(?:please\s+)?(?:request|queue|get|download|select|choose)\s+(?:the\s+)?(?:option|candidate|release|result)\s*\#?\s*([1-8])[.!]?$").unwrap()
});
static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ix)\b(?:options?|candidates?|results?)\s*(?:\#?\s*\d+|one|two|three|four|five|six|seven|eight)\b|\b(?:first|second|third|fourth|last)\s+(?:one|result|release|option|candidate)\b|\b(?:that|this|the)\s+(?:release|option|candidate|result)\b|\b[a-f0-9]{64}\b").unwrap()
});
static LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:[a-z][a-z0-9+.-]*://|\b(?:magnet:|https?:|www\.)|\.torrent\b)").unwrap()
});

pub(super) fn requested(text: &str) -> bool {
    SEARCH.is_match(text) && !SOFTWARE.is_match(text)
}

pub(super) fn media_link(text: &str) -> bool {
    MEDIA_LINK.is_match(text)
}

pub(super) fn has_link(text: &str) -> bool {
    LINK.is_match(text)
}

pub(super) fn selection(text: &str) -> Option<usize> {
    SELECTION
        .captures(text.trim())?
        .get(1)?
        .as_str()
        .parse()
        .ok()
}

pub(super) fn references_choice(text: &str) -> bool {
    REFERENCE.is_match(text)
}

#[derive(Serialize, Deserialize)]
pub(super) struct Candidate {
    id: String,
    title: String,
    label: String,
    year: Option<u64>,
    kind: Option<String>,
    season: Option<u64>,
    episode: Option<u64>,
}

impl Candidate {
    fn from_value(value: &Value) -> Option<Self> {
        let id = value["candidate_id"].as_str()?;
        if id.len() != 64
            || !id
                .bytes()
                .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
            || value.get("acquisition_authorized") != Some(&Value::Bool(false))
        {
            return None;
        }
        let title = label(&value["title"], 160)?;
        let edition = label(&value["display_name"], 400).unwrap_or_else(|| title.clone());
        let mut fields = vec![format!("“{edition}”")];
        let year = value["year"].as_u64().filter(|n| (1880..=2100).contains(n));
        if let Some(year) = year {
            fields.push(year.to_string());
        }
        if let Some(n) = value["claimed_resolution"]
            .as_u64()
            .filter(|n| (480..=2160).contains(n))
        {
            fields.push(format!("{n}p"));
        }
        if let Some(codec @ ("hevc" | "h264" | "av1" | "vp9")) = value["claimed_codec"].as_str() {
            fields.push(codec.to_uppercase());
        }
        Some(Self {
            id: id.to_owned(),
            title,
            label: fields.join(" · "),
            year,
            kind: value["kind"]
                .as_str()
                .filter(|s| matches!(*s, "movie" | "tv" | "other"))
                .map(str::to_owned),
            season: value["season"].as_u64().filter(|n| *n <= 200),
            episode: value["episode"].as_u64().filter(|n| *n <= 2000),
        })
    }

    pub(super) fn into_request(self) -> MediaCall {
        let mut arguments = Map::from_iter([
            ("title".into(), self.title.into()),
            ("candidate_id".into(), self.id.into()),
        ]);
        if let Some(year) = self.year {
            arguments.insert("year".into(), year.into());
        }
        if self.kind.as_deref() == Some("tv") {
            if let Some(season) = self.season {
                arguments.insert("season".into(), season.into());
                if let Some(episode) = self.episode {
                    arguments.insert("episode".into(), episode.into());
                }
            }
        }
        if let Some(kind) = self.kind {
            arguments.insert("kind".into(), kind.into());
        }
        MediaCall {
            name: "media_request".into(),
            arguments,
        }
    }
}

// Replace markup, URLs, path separators, controls and directionality marks.
// Dots become spaces so index-supplied domain names cannot become clickable.
pub(super) fn label(value: &Value, max: usize) -> Option<String> {
    let raw = value.as_str()?.trim();
    if raw.chars().count() > max || has_link(raw) {
        return None;
    }
    let clean: String = raw
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '\'' | '’' | '(' | ')' | ',' | '&') {
                c
            } else {
                ' '
            }
        })
        .collect();
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    (!clean.is_empty()).then(|| clean.chars().take(160).collect())
}

pub(super) fn read(receipt: &Value) -> Result<(String, Vec<Candidate>)> {
    ensure!(receipt["ok"] == true, "index lookup failed");
    let result = &receipt["result"];
    ensure!(
        result["untrusted_provider_data"] == true,
        "unexpected release metadata"
    );
    let items = result["results"]
        .as_array()
        .context("release results missing")?;
    match result["status"].as_str() {
        Some("pending") => {
            return Ok((
                "The release index is still searching. Ask me to search again shortly.".into(),
                vec![],
            ))
        }
        Some("unavailable") => {
            return Ok((
                "The release index is unavailable. You can try the search again.".into(),
                vec![],
            ))
        }
        Some("ready") => {}
        _ => anyhow::bail!("unknown release-search status"),
    }
    let mut choices = Vec::<Candidate>::new();
    for candidate in items.iter().take(20).filter_map(Candidate::from_value) {
        if !choices.iter().any(|c| c.id == candidate.id) {
            choices.push(candidate);
            if choices.len() == MAX_CHOICES {
                break;
            }
        }
    }
    if choices.is_empty() {
        return Ok(("No selectable releases were returned.".into(), choices));
    }
    let mut reply = "Available releases".to_owned();
    for (index, choice) in choices.iter().enumerate() {
        reply.push_str(&format!("\n{}. {}", index + 1, choice.label));
    }
    reply.push_str("\n\nReply “Request option 1” with the number you want.");
    Ok((reply, choices))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn release_data_remains_inert_and_selection_is_explicit() {
        let id = "a".repeat(64);
        let row = json!({"candidate_id":id, "title":"Example", "display_name":"Example.2160p", "acquisition_authorized":false, "year":2008, "claimed_resolution":2160, "download":"magnet:?private"});
        let mut malicious = row.clone();
        malicious["candidate_id"] = "b".repeat(64).into();
        malicious["title"] = "https://private.example/now".into();
        let mut authorized = row.clone();
        authorized["acquisition_authorized"] = true.into();
        let (message, choices) = read(&json!({"ok":true,"result":{"status":"ready","untrusted_provider_data":true,"results":[malicious, authorized, row, row]}})).unwrap();
        assert_eq!(choices.len(), 1);
        assert!(message.contains("1. “Example 2160p” · 2008 · 2160p"));
        assert!(
            !message.contains(&id) && !message.contains("magnet") && !message.contains("https")
        );
        let selection_call = choices.into_iter().next().unwrap().into_request();
        assert_eq!(selection_call.arguments["candidate_id"], id);
        assert_eq!(selection_call.arguments["year"], 2008);
        assert_eq!(selection("Please request option 1."), Some(1));
        for text in [
            "option 1",
            "don't queue option 1",
            "request option 1 or 2",
            "maybe the first result",
        ] {
            assert!(
                references_choice(text) && selection(text).is_none(),
                "{text}"
            );
        }
        assert!(requested("Search releases for Example"));
        assert!(requested("Search the release index for Example"));
        assert!(!requested("Find GitHub releases"));
        assert!(!requested("List releases for the npm package"));
    }
}
