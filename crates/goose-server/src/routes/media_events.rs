//! Private inbound milestone delivery from the paired Henry Media consumer.
//! This route never enters the agent, chat reply path, or ordinary bearer router.

use crate::middleware::{auth, loopback};
use crate::state::AppState;
use axum::{
    extract::{ConnectInfo, DefaultBodyLimit, FromRequest, Path, Request, State},
    http::{header, HeaderMap, StatusCode},
    routing::post,
    Json, Router,
};
use permagent::config::home_server::{self, Enrollment};
use permagent::events::{self, PermagentEvent, PermagentEventType};
use permagent::session::media_receipt::{self, Delivery};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, LazyLock},
};
use uuid::Uuid;

static SESSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[A-Za-z0-9][A-Za-z0-9._-]{0,127}\z").unwrap());
static UNSAFE_TITLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{C}").unwrap());
const LEGACY_ORIGIN: &str = "https://100.118.4.87:8920";
static PLAYBACK_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"\A/Videos/[a-f0-9]{32}/stream\?Static=true",
        r"(?:&MediaSourceId=[a-f0-9]{32})?\z"
    ))
    .unwrap()
});

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Milestone {
    Accepted,
    Queued,
    Started,
    ActionRequired,
    Failed,
    Ready,
    Cancelled,
}

impl Milestone {
    fn label(self) -> &'static str {
        match self {
            Self::Accepted => "Request accepted",
            Self::Queued => "Queued for download",
            Self::Started => "Download started",
            Self::ActionRequired => "Action required",
            Self::Failed => "Request failed",
            Self::Ready => "Ready to watch in Jellyfin",
            Self::Cancelled => "Request cancelled",
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Packet {
    event_id: i64,
    job_id: String,
    milestone: Milestone,
    title: String,
    // Required in v1, including when null.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    playback_url: Option<String>,
    message_id: String,
}

impl Packet {
    fn validate(
        &self,
        session: &str,
        key: &str,
        origin: &str,
        prefix: &str,
    ) -> Result<(), StatusCode> {
        let valid_job = Uuid::parse_str(&self.job_id).is_ok_and(|id| id.to_string() == self.job_id);
        if !SESSION.is_match(session)
            || !valid_job
            || self.event_id <= 0
            || !(1..=300).contains(&self.title.chars().count())
            || UNSAFE_TITLE.is_match(&self.title)
            || self.playback_url.as_ref().is_some_and(|link| {
                self.milestone != Milestone::Ready
                    || !link
                        .strip_prefix(origin)
                        .is_some_and(|path| PLAYBACK_PATH.is_match(path))
            })
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        // All three identity components are ASCII, so this compact encoding is
        // byte-identical to the Python sender's json.dumps(...,separators=(',',':')).
        let identity = serde_json::to_vec(&(session, &self.job_id, self.milestone))
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let expected = format!("{prefix}{}", hex::encode(Sha256::digest(identity)));
        if self.message_id != expected || key != expected {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(())
    }

    fn render(&self, legacy: bool) -> String {
        let label = if self.milestone == Milestone::Ready && !legacy {
            "Ready to watch"
        } else {
            self.milestone.label()
        };
        let mut body = format!("{label}. ");
        for c in self.title.chars() {
            // Titles are data inside Markdown-capable clients. Escape link syntax,
            // including the punctuation in a bare URL, and flatten Unicode line separators.
            if c.is_ascii_punctuation() {
                body.push('\\');
            }
            body.push(if matches!(c, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                c
            });
        }
        if let Some(link) = &self.playback_url {
            body.push('\n');
            body.push_str(link);
        }
        body
    }
}

#[derive(Serialize)]
struct Receipt {
    event_id: i64,
    message_id: String,
}

#[derive(Clone)]
struct Receiver {
    app: Arc<AppState>,
    vault: Option<PathBuf>,
}

pub(super) fn routes(app: Arc<AppState>) -> Router {
    let vault = match std::env::var_os("PERMAGENT_HENRY_MEDIA_VAULT") {
        Some(path) => Some(PathBuf::from(path)).filter(|path| path.is_absolute()),
        None => dirs::home_dir()
            .map(|home| home.join("Library/Application Support/HenryHomeLab/permagent-media")),
    };
    Router::new()
        .route("/api/sessions/{session_id}/media-events", post(receive))
        .layer(DefaultBodyLimit::max(8192))
        .with_state(Receiver { app, vault })
}

fn one_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

async fn receive(
    State(receiver): State<Receiver>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(session_id): Path<String>,
    request: Request,
) -> Result<Json<Receipt>, StatusCode> {
    if !peer.ip().is_loopback() {
        return Err(StatusCode::FORBIDDEN);
    }
    loopback::check_direct_local_request(
        request.headers(),
        request.uri().authority().map(|a| a.as_str()),
    )
    .map_err(|(status, _)| status)?;
    let provided = one_header(request.headers(), header::AUTHORIZATION.as_str())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !home_server::valid_scoped_token(provided) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let legacy_vault = receiver.vault.clone();
    let (token, origin, connection_id) = tokio::task::spawn_blocking(move || {
        let unavailable = StatusCode::SERVICE_UNAVAILABLE;
        match Enrollment::load().map_err(|_| unavailable)? {
            Some(Enrollment::PrivateMedia(gateway)) => {
                let token = gateway.enrolled_relay_token().map_err(|_| unavailable)?;
                let origin = gateway.playback_origin().map_err(|_| unavailable)?;
                Ok((token, origin, Some(gateway.id)))
            }
            Some(Enrollment::Disabled) => Err(unavailable),
            None => {
                let token = home_server::relay_token(legacy_vault.as_deref().ok_or(unavailable)?)
                    .map_err(|_| unavailable)?;
                Ok((token, LEGACY_ORIGIN.to_owned(), None))
            }
        }
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)??;
    auth::validate_token_value(Some(&token), Some(provided))?;
    // Fail closed on a mis-provisioned credential reused from the normal auth plane.
    if auth::validate_with_devices(
        receiver.app.daemon_token.as_deref(),
        &receiver.app.device_registry,
        Some(provided),
    )
    .is_ok()
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let key = one_header(request.headers(), "idempotency-key")
        .ok_or(StatusCode::BAD_REQUEST)?
        .to_owned();
    let Json(packet) = Json::<Packet>::from_request(request, &())
        .await
        .map_err(|rejection| rejection.status())?;
    let legacy = connection_id.is_none();
    let prefix = if legacy {
        "henry-media-"
    } else {
        "private-media-"
    };
    packet.validate(&session_id, &key, &origin, prefix)?;
    let pool = receiver
        .app
        .session_manager()
        .pool_clone()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let bound = if let Some(connection_id) = connection_id {
        // The hub recorded this job from the gateway's receipt. A relay cannot bind
        // an arbitrary conversation by sending a callback or editing its own files.
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM henry_media_turns t
            JOIN private_media_connections c USING(session_id)
            WHERE t.session_id=? AND t.accepted_job_id=? AND c.server=?)",
        )
        .bind(&session_id)
        .bind(&packet.job_id)
        .bind(connection_id)
        .fetch_one(&pool)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    } else {
        let vault = receiver
            .vault
            .clone()
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let session = session_id.clone();
        let job = packet.job_id.clone();
        tokio::task::spawn_blocking(move || private_vault::bound(&vault, &session, &job))
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)??
    };
    if !bound {
        return Err(StatusCode::FORBIDDEN);
    }
    let digest = hex::encode(Sha256::digest(
        serde_json::to_vec(&packet).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
    ));
    let notify = receiver.app.media_push.is_some()
        && receiver
            .app
            .device_registry
            .has_media_recipient(&session_id);
    match media_receipt::record(
        &pool,
        &session_id,
        packet.event_id,
        &packet.message_id,
        &digest,
        packet.render(legacy),
        notify,
    )
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    {
        Delivery::Replayed => {}
        Delivery::UnknownSession => return Err(StatusCode::NOT_FOUND),
        Delivery::Conflict => return Err(StatusCode::CONFLICT),
        Delivery::Appended => {
            events::emit(PermagentEvent::new(
                PermagentEventType::SessionMessageAppended,
                serde_json::json!({"session_id": session_id}),
            ));
            if notify {
                super::media_push::wake(&receiver.app);
            }
        }
    }
    Ok(Json(Receipt {
        event_id: packet.event_id,
        message_id: packet.message_id,
    }))
}

#[cfg(unix)]
mod private_vault {
    use axum::http::StatusCode;
    use rusqlite::{Connection, OpenFlags};
    use std::{path::Path, time::Duration};
    const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

    pub(super) fn bound(vault: &Path, session: &str, job: &str) -> Result<bool, StatusCode> {
        permagent::config::home_server::verify_legacy_relay_journal(vault)
            .map_err(|_| UNAVAILABLE)?;
        // Only the owner can modify the checked directory. Ask SQLite itself to reject
        // symlinks too, and never create, migrate, or advance the source's journal.
        let db = Connection::open_with_flags(
            vault.join("events.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|_| UNAVAILABLE)?;
        db.busy_timeout(Duration::from_secs(1))
            .map_err(|_| UNAVAILABLE)?;
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM bindings WHERE conversation=?1 AND job=?2)",
            [session, job],
            |row| row.get(0),
        )
        .map_err(|_| UNAVAILABLE)
    }
}

// Paired enrollment depends on the owner-only Unix journal and credential checks.
#[cfg(not(unix))]
mod private_vault {
    use axum::http::StatusCode;
    use std::path::Path;
    pub(super) fn bound(_: &Path, _: &str, _: &str) -> Result<bool, StatusCode> {
        Err(StatusCode::SERVICE_UNAVAILABLE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Produced by the HomeServer consumer's compact-JSON SHA-256 algorithm.
    const ID: &str = "henry-media-714c31018f2eedd900279d7c9ae5d1d3ffb6ae21b6748d7715d280282702af1c";

    #[test]
    fn matches_wire_identity_and_rejects_unsafe_titles_and_playback_links() {
        let valid = json!({
            "event_id": 10, "job_id": "123e4567-e89b-12d3-a456-426614174000",
            "milestone": "ready", "title": "A [title](https://invalid.example)",
            "playback_url": "https://100.118.4.87:8920/Videos/0123456789abcdef0123456789abcdef/stream?Static=true&MediaSourceId=0123456789abcdef0123456789abcdef",
            "message_id": ID,
        });
        let packet: Packet = serde_json::from_value(valid.clone()).unwrap();
        assert!(packet
            .validate("session-17", ID, LEGACY_ORIGIN, "henry-media-")
            .is_ok());
        assert!(packet
            .validate("other-session", ID, LEGACY_ORIGIN, "henry-media-")
            .is_err());
        assert!(packet
            .validate("session-17", "bad-key", LEGACY_ORIGIN, "henry-media-")
            .is_err());
        let body = packet.render(true);
        assert!(body.starts_with(
            r"Ready to watch in Jellyfin. A \[title\]\(https\:\/\/invalid\.example\)"
        ));
        assert_eq!(body.lines().count(), 2);

        for (field, value) in [
            ("event_id", json!(0)), ("event_id", json!(true)),
            ("title", json!("")), ("title", json!("a".repeat(301))),
            ("title", json!("a\u{202e}b")), ("title", json!("title\nnext")),
            ("title", json!("private\u{e000}use")),
            ("job_id", json!("123E4567-E89B-12D3-A456-426614174000")),
            ("milestone", json!("unknown")), ("milestone", json!("queued")),
            ("playback_url", json!("https://100.118.4.87:8920/Videos/0123456789abcdef0123456789abcdef/stream?Static=true&api_key=abc")),
            ("playback_url", json!("https://other.host:8920/Videos/0123456789abcdef0123456789abcdef/stream?Static=true")),
            ("playback_url", json!("https://100.118.4.87:8920/Videos/0123456789abcdef0123456789abcdef/stream?Static=true\n")),
            ("extra", json!("unknown field")),
        ] {
            let mut bad = valid.clone();
            bad[field] = value;
            assert!(!serde_json::from_value::<Packet>(bad).is_ok_and(|p| p.validate("session-17", ID, LEGACY_ORIGIN, "henry-media-").is_ok()), "{field}");
        }
        let mut missing = valid;
        missing.as_object_mut().unwrap().remove("playback_url");
        assert!(serde_json::from_value::<Packet>(missing).is_err());
    }
}
