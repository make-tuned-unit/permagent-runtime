//! Household media is a separate, local-only chat execution path. The general agent,
//! extensions, prompt builder, telemetry and post-turn workers never see these turns.
mod local;
mod releases;
mod store;

use super::errors::ErrorResponse;
use crate::middleware::auth::AuthPrincipal;
use crate::state::AppState;
use permagent::conversation::message::Message;
use regex::Regex;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use std::sync::LazyLock;

pub(super) enum Answer {
    Done(String),
    Held(String),
}
impl From<&str> for Answer {
    fn from(text: &str) -> Self {
        Self::Done(text.into())
    }
}
impl From<String> for Answer {
    fn from(text: String) -> Self {
        Self::Done(text)
    }
}

const HOLD: &str = "Private media is unavailable right now. Your request stayed in this conversation. No media job has been confirmed.";
const UNCONFIRMED: &str = "I couldn’t confirm a media job. You can ask me to check the library or request a specific movie or episode.";
const UNSUPPORTED: &str =
    "Private media supports text requests. Please send the title or ask about your library here.";

// A dedicated private session is definitive, including single-word titles. These
// cues also protect ordinary chat when its first media request has a clear intent.
static MEDIA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
    r"(?ix)\b(movies?|films?|cinema|episodes?|sitcom|jellyfin|watchlist|blu[\s-]?ray|",
    r"tv\s+(?:show|series)|season\s+(?:\d+|finale|premiere)|s\d{1,2}e\d{1,3}|henry[\s-]+media|",
    r"media[\s-]+(?:queue|library|server|job|request)|prime\s+video|netflix|criterion\s+channel|letterboxd)\b"
)).expect("valid private media intent pattern")
});

static WATCH_OR_EDITION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
    r"(?ix)\b(?:what\s+(?:can|should)\s+(?:i|we)\s+watch|(?:want\s+to|where\s+can\s+(?:i|we)|",
    r"let.s|(?:could|can)\s+(?:i|we))\s+(?:watch|stream)|(?:request|track|queue|get|download|find)",
    r"\s+.{1,120}\s(?:in\s+(?:native\s+)?(?:4k|uhd|2160p|1080p)|\(?(?:19|20)\d{2}\)?))\b"
)).expect("valid private viewing cues")
});

static TITLE_REQUEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"^(?i:(?:hey\s+henry[, ]*|henry[, ]*)?(?:(?:can|could|would)\s+you\s+)?(?:please\s+)?(?:get|fetch|download|request|track|queue|save|watch|stream)\s+(?:me\s+)?)(?:["“']|\p{Lu})"#
).expect("valid private title cue")
});

static ORDINARY_WORK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
    r"(?ix)\b(?:pull\s+requests?|prs?|ci|checks?|builds?|logs?|pipelines?|branch|git(?:hub)?|commits?|",
    r"tests?|docs?|documentation|issues?|tickets?|project|releases?|server|events?|files?|",
    r"monitors?|displays?|resolution|buffer|bytes?|code|commands?|stdout|stderr|metrics|apple\s+watch)\b"
)).expect("valid ordinary work cues")
});

static REQUEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?ix)^(?:/media\s+)?(?:hey\s+henry[, ]*|henry[, ]*)?(?:(?:can|could|would|will)\s+you\s+|i\s+(?:(?:would\s+like|want|need)\s+(?:you\s+)?to\s+)|yes[, ]+)?(?:please\s+)?(?:request|queue|track|add|save|get|download|fetch|acquire|order|obtain)\b"
).expect("valid media request verbs")
});

pub(super) fn matches_intent(text: &str) -> bool {
    let text = text.trim();
    let explicit = text
        .split_whitespace()
        .next()
        .is_some_and(|word| word.eq_ignore_ascii_case("/media"));
    explicit
        || releases::requested(text)
        || releases::media_link(text)
        || MEDIA.is_match(text)
        || (!ORDINARY_WORK.is_match(text)
            && (WATCH_OR_EDITION.is_match(text) || TITLE_REQUEST.is_match(text)))
}

fn explicitly_requests_job(text: &str) -> bool {
    let normalized = text.to_lowercase().replace('’', "'");
    REQUEST.is_match(&normalized)
        && ![
            "don't",
            "do not",
            "not yet",
            "without",
            "never",
            "no need",
            "can i",
            "how do",
            "how to",
            "did you",
            "did i",
            "status of",
            "what is",
            "what's",
        ]
        .iter()
        .any(|s| normalized.contains(s))
}

pub(super) fn legacy_request_id(message: &Message) -> String {
    message
        .id
        .as_ref()
        .filter(|id| !id.is_empty() && id.len() <= 160)
        .cloned()
        .unwrap_or_else(|| {
            format!(
                "legacy-{}",
                hex::encode(Sha256::digest(format!(
                    "{}:{}",
                    message.created,
                    message.as_concat_text()
                )))
            )
        })
}

fn unavailable() -> ErrorResponse {
    ErrorResponse::service_unavailable("Private conversation storage is unavailable. Try again.")
}

pub(super) async fn is_private(state: &AppState, session_id: &str) -> Result<bool, ErrorResponse> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|_| unavailable())?;
    store::is_private(&pool, session_id)
        .await
        .map_err(|_| unavailable())
}

/// Whether [`classify`] would take this message, without marking anything.
pub(super) async fn would_take(
    state: &AppState,
    session_id: &str,
    message: &Message,
) -> Result<bool, ErrorResponse> {
    Ok(matches_intent(&message.as_concat_text()) || is_private(state, session_id).await?)
}

/// Whether a paired device needs Face ID for this private media message: it
/// could queue a download. Searching and job status do not. The one place for
/// this rule, so that the owner can relax it here.
pub(super) fn needs_owner(text: &str) -> bool {
    local::may_queue(text)
}

/// Persist the boundary before returning control to any route that could start a provider.
pub(super) async fn classify(
    state: &AppState,
    session_id: &str,
    message: &Message,
    history: Option<&[Message]>,
) -> Result<Option<SqlitePool>, ErrorResponse> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|_| unavailable())?;
    let candidate = matches_intent(&message.as_concat_text())
        || history.is_some_and(|h| {
            h.iter().any(|m| {
                m.id.as_deref().is_some_and(|id| {
                    id.starts_with("henry-media-")
                        || id.starts_with("private-media-")
                        || id.starts_with("private-turn-")
                }) || matches_intent(&m.as_concat_text())
            })
        });
    if candidate {
        store::mark_private(&pool, session_id)
            .await
            .map_err(|_| unavailable())?;
    } else if !store::is_private(&pool, session_id)
        .await
        .map_err(|_| unavailable())?
    {
        return Ok(None);
    }
    Ok(Some(pool))
}

pub(super) async fn bind_device(
    state: &AppState,
    pool: &SqlitePool,
    session_id: &str,
    principal: Option<&AuthPrincipal>,
) -> Result<(), ErrorResponse> {
    let caller = match principal {
        Some(AuthPrincipal::Device(id)) => Some(id.as_str()),
        _ => None,
    };
    if let Some(id) = store::origin(pool, session_id, caller)
        .await
        .map_err(|_| unavailable())?
    {
        state
            .device_registry
            .bind_media_origin(&id, session_id)
            .map_err(|_| unavailable())?;
    }
    Ok(())
}

pub(super) async fn respond(
    pool: &SqlitePool,
    session: &str,
    request: &str,
    message: &Message,
    attachments: bool,
) -> Result<Message, ErrorResponse> {
    let text = message.as_concat_text();
    let text_only = message.role == rmcp::model::Role::User
        && !attachments
        && message.has_only_text_content()
        && !text.trim().is_empty()
        && text.len() <= 8192;
    let connection = local::Connection::selected().ok().flatten();
    let key = connection.as_ref().map(local::Connection::key);
    let turn = store::begin(pool, session, request, &text, text_only, key.as_deref()).await?;
    if let Some(reply) = turn.reply {
        return Ok(reply);
    }
    let answer = if !text_only {
        UNSUPPORTED.into()
    } else if !turn.same_server && connection.is_some() {
        Answer::Held("This conversation belongs to a different home server connection. Start a new private media conversation to use the current server.".into())
    } else if let Some(connection) = connection {
        match tokio::time::timeout(
            std::time::Duration::from_secs(180),
            local::run(pool, session, request, &text, turn.call, connection),
        )
        .await
        {
            Ok(Ok(answer)) => answer,
            _ => Answer::Held(HOLD.into()),
        }
    } else {
        Answer::Held(HOLD.into())
    };
    store::finish(pool, session, request, answer).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn classifies_private_turns_before_a_model_is_chosen() {
        for text in [
            "Could we watch Arrival tonight?",
            "Find a film about space",
            "S02E03 in 4K",
            "Show my Jellyfin queue",
            "Track Big Buck Bunny for me",
        ] {
            assert!(matches_intent(text), "{text}");
        }
        for ordinary in [
            "Please summarize my meeting notes.",
            "Watch PR #1213 until CI passes",
            "My Apple Watch is slow",
            "Find Rust docs",
            "Track Project Launch",
            "Plot a time series",
            "Stream the build logs",
            "Find a 4K monitor",
            "Could we watch the build until it finishes?",
        ] {
            assert!(!matches_intent(ordinary), "{ordinary}");
        }
        assert!(matches_intent("/media arrival"));
        assert!(matches_intent("please get Big Buck Bunny in native 4K"));
        assert!(!explicitly_requests_job(
            "Don't download this movie; just check my library."
        ));
        assert!(explicitly_requests_job(
            "Please request that movie in 2160p."
        ));
    }
}
