//! Optional generic wake-up alerts. Authenticated history remains the source of truth.
use std::{
    fs::OpenOptions,
    io::Read,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    extract::{Extension, State},
    http::StatusCode,
    Json,
};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::{
    device_registry::{AlertEnvironment, DeviceRegistry, PendingAlert, PushRegistration},
    middleware::auth::AuthPrincipal,
    state::AppState,
};

const TOPIC: &str = "ai.permagent.ios";
const PAYLOAD: &str =
    r#"{"aps":{"alert":{"title":"Permagent","body":"You have a conversation update."}}}"#;

pub(crate) struct Apns {
    client: Client,
    environment: AlertEnvironment,
    key: EncodingKey,
    key_id: String,
    team_id: String,
    jwt: Mutex<Option<(Instant, String)>>,
    wake: Arc<Notify>,
}

impl Apns {
    pub(crate) fn configured() -> Option<Arc<Self>> {
        let path = std::env::var_os("PERMAGENT_APNS_KEY_FILE")?;
        let sender = Self::load(
            Path::new(&path),
            std::env::var("PERMAGENT_APNS_ENVIRONMENT").ok(),
            std::env::var("PERMAGENT_APNS_KEY_ID").ok(),
            std::env::var("PERMAGENT_APNS_TEAM_ID").ok(),
        )
        .map(Arc::new);
        if sender.is_none() {
            tracing::warn!("Media push configuration unavailable; check the APNs environment, team ID, key ID and private signing file");
        }
        sender
    }

    /// The loader behind [`Apns::configured`], with its settings passed in so
    /// tests can run it without touching the process environment.
    fn load(
        path: &Path,
        environment: Option<String>,
        key_id: Option<String>,
        team_id: Option<String>,
    ) -> Option<Self> {
        let build = || -> Option<Self> {
            let environment = match environment?.as_str() {
                "sandbox" => AlertEnvironment::Sandbox,
                "production" => AlertEnvironment::Production,
                _ => return None,
            };
            let key_id = key_id?;
            let team_id = team_id?;
            if [&key_id, &team_id].iter().any(|s| {
                s.len() != 10
                    || !s
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            }) {
                return None;
            }
            let mut options = OpenOptions::new();
            options.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            }
            let file = options.open(path).ok()?;
            let metadata = file.metadata().ok()?;
            if !metadata.is_file() || metadata.len() > 16_384 {
                return None;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if metadata.mode() & 0o077 != 0
                    || metadata.uid() != unsafe { libc::geteuid() }
                    || metadata.nlink() != 1
                {
                    return None;
                }
            }
            let mut bytes = Vec::new();
            file.take(16_385).read_to_end(&mut bytes).ok()?;
            if bytes.len() > 16_384 {
                return None;
            }
            let key = EncodingKey::from_ec_pem(&bytes).ok()?;
            let client = Client::builder()
                .https_only(true)
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .http2_prior_knowledge()
                .timeout(Duration::from_secs(10))
                .build()
                .ok()?;
            Some(Self {
                client,
                environment,
                key,
                key_id,
                team_id,
                jwt: Mutex::new(None),
                wake: Arc::new(Notify::new()),
            })
        };
        build()
    }

    fn bearer(&self) -> Result<String, jsonwebtoken::errors::Error> {
        let mut cache = self.jwt.lock().unwrap();
        if let Some((issued, token)) = &*cache {
            if issued.elapsed() < Duration::from_secs(45 * 60) {
                return Ok(token.clone());
            }
        }
        #[derive(Serialize)]
        struct Claims<'a> {
            iss: &'a str,
            iat: i64,
        }
        let mut header = Header::new(Algorithm::ES256);
        header.kid = Some(self.key_id.clone());
        let token = jsonwebtoken::encode(
            &header,
            &Claims {
                iss: &self.team_id,
                iat: chrono::Utc::now().timestamp(),
            },
            &self.key,
        )?;
        *cache = Some((Instant::now(), token.clone()));
        Ok(token)
    }

    fn request(
        &self,
        pending: &PendingAlert,
    ) -> Result<reqwest::RequestBuilder, jsonwebtoken::errors::Error> {
        let host = match self.environment {
            AlertEnvironment::Sandbox => "api.sandbox.push.apple.com",
            AlertEnvironment::Production => "api.push.apple.com",
        };
        Ok(self
            .client
            .post(format!(
                "https://{host}/3/device/{}",
                pending.registration.token
            ))
            .bearer_auth(self.bearer()?)
            .header("apns-id", &pending.generation)
            .header("apns-topic", TOPIC)
            .header("apns-push-type", "alert")
            .header("apns-priority", "10")
            .header(
                "apns-expiration",
                (chrono::Utc::now().timestamp() + 3600).to_string(),
            )
            .header("apns-collapse-id", "conversation-update")
            .header("content-type", "application/json")
            .body(PAYLOAD))
    }

    async fn send(&self, pending: &PendingAlert) -> Delivery {
        if pending.registration.environment != self.environment {
            return Delivery::Retry;
        }
        let Ok(request) = self.request(pending) else {
            return Delivery::Retry;
        };
        let result = request.send().await;
        // reqwest errors may contain the device URL. Log only the status class.
        let Ok(response) = result else {
            return Delivery::Retry;
        };
        match response.status() {
            StatusCode::OK => Delivery::Sent,
            StatusCode::GONE => Delivery::Retire,
            StatusCode::BAD_REQUEST => {
                #[derive(Deserialize)]
                struct Rejection {
                    reason: String,
                }
                match response.json::<Rejection>().await {
                    Ok(body) if body.reason == "BadDeviceToken" => Delivery::Retire,
                    _ => Delivery::Retry,
                }
            }
            _ => Delivery::Retry,
        }
    }

    pub(crate) fn start(self: &Arc<Self>, state: &Arc<AppState>) {
        let weak = Arc::downgrade(state);
        let wake = self.wake.clone();
        tokio::spawn(async move {
            let mut retry = Duration::from_secs(60);
            loop {
                let Some(state) = weak.upgrade() else {
                    break;
                };
                let Some(sender) = &state.media_push else {
                    break;
                };
                let registry = &state.device_registry;
                let mut failed = dispatch_outbox(&state).await.is_err();
                if !failed {
                    for alert in registry.pending_alerts() {
                        match sender.send(&alert).await {
                            Delivery::Sent => {
                                failed |= registry.finish_alert(&alert, false).is_err()
                            }
                            Delivery::Retire => {
                                failed |= registry.finish_alert(&alert, true).is_err()
                            }
                            Delivery::Retry => failed = true,
                        }
                    }
                }
                drop(state);
                if failed {
                    tracing::warn!("Generic media push pending; retrying after backoff");
                    tokio::time::sleep(retry).await;
                    retry = (retry * 2).min(Duration::from_secs(900));
                } else {
                    retry = Duration::from_secs(60);
                    tokio::select! { _ = wake.notified() => {}, _ = tokio::time::sleep(Duration::from_secs(60)) => {} }
                }
            }
        });
    }
}
enum Delivery {
    Sent,
    Retire,
    Retry,
}

pub(crate) async fn register(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<AuthPrincipal>,
    Json(mut registration): Json<PushRegistration>,
) -> Result<StatusCode, StatusCode> {
    let AuthPrincipal::Device(id) = principal else {
        return Err(StatusCode::FORBIDDEN);
    };
    if registration.token.is_empty()
        || registration.token.len() > 1024
        || !registration.token.len().is_multiple_of(2)
        || !registration.token.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let sender = state
        .media_push
        .as_ref()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if registration.environment != sender.environment {
        return Err(StatusCode::CONFLICT);
    }
    registration.token.make_ascii_lowercase();
    store(&state.device_registry, &id, Some(registration))
}

/// Resolve a content-free notification tap on the paired connection.
pub(crate) async fn latest(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<AuthPrincipal>,
) -> Result<axum::response::Response, StatusCode> {
    use axum::response::IntoResponse;
    let AuthPrincipal::Device(id) = principal else {
        return Err(StatusCode::FORBIDDEN);
    };
    let Some(session) = state.device_registry.latest_alert_session(&id) else {
        return Ok(StatusCode::NO_CONTENT.into_response());
    };
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let exists = permagent::session::media_transcript::is_private(&pool, &session)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(if exists {
        Json(serde_json::json!({"session_id": session})).into_response()
    } else {
        StatusCode::NO_CONTENT.into_response()
    })
}

pub(crate) async fn unregister(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<AuthPrincipal>,
) -> Result<StatusCode, StatusCode> {
    let AuthPrincipal::Device(id) = principal else {
        return Err(StatusCode::FORBIDDEN);
    };
    store(&state.device_registry, &id, None)
}

fn store(
    registry: &DeviceRegistry,
    id: &str,
    registration: Option<PushRegistration>,
) -> Result<StatusCode, StatusCode> {
    match registry.set_push_registration(id, registration) {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(StatusCode::FORBIDDEN),
        Err(_) => Err(StatusCode::SERVICE_UNAVAILABLE),
    }
}

/// Move committed wake-ups to the registered device before contacting APNs.
async fn dispatch_outbox(state: &AppState) -> anyhow::Result<()> {
    use permagent::session::media_receipt::{clear_alert, pending_alerts};
    let pool = state.session_manager().pool_clone().await?;
    for (session, generation) in pending_alerts(&pool).await? {
        state
            .device_registry
            .queue_media_alert(&session, &generation)
            .map_err(|_| anyhow::anyhow!("could not persist the pending device notification"))?;
        clear_alert(&pool, &session, &generation).await?;
    }
    Ok(())
}

pub(crate) fn wake(state: &AppState) {
    if let Some(sender) = &state.media_push {
        sender.wake.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(path: &Path) -> Option<Apns> {
        Apns::load(
            path,
            Some("sandbox".to_owned()),
            Some("TESTKEY123".to_owned()),
            Some("TESTTEAM12".to_owned()),
        )
    }

    fn key_file(dir: &Path, name: &str, contents: &[u8], mode: u32) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, contents).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[test]
    fn the_apns_key_loader_accepts_an_ec_pem_and_refuses_anything_else() {
        // Everything here goes through the loader the daemon uses, so a change
        // to its checks (key format, file ownership, mode, links, size) fails
        // a test rather than passing around it.
        let dir = tempfile::tempdir().unwrap();
        let pem = rcgen::KeyPair::generate().unwrap().serialize_pem();
        let good = key_file(dir.path(), "good.p8", pem.as_bytes(), 0o600);
        assert!(load(&good).is_some(), "a real EC key loads");

        let garbage = key_file(dir.path(), "garbage.p8", b"not a key", 0o600);
        assert!(load(&garbage).is_none());
        let truncated = key_file(
            dir.path(),
            "truncated.p8",
            &pem.as_bytes()[..pem.len() / 2],
            0o600,
        );
        assert!(load(&truncated).is_none());
        let readable = key_file(dir.path(), "readable.p8", pem.as_bytes(), 0o644);
        assert!(load(&readable).is_none(), "group/world readable key");
        let huge = key_file(dir.path(), "huge.p8", &vec![b'a'; 20_000], 0o600);
        assert!(load(&huge).is_none(), "oversized key file");
        assert!(load(&dir.path().join("missing.p8")).is_none());

        let link = dir.path().join("link.p8");
        std::os::unix::fs::symlink(&good, &link).unwrap();
        assert!(load(&link).is_none(), "a symlinked key file");
        let twin = dir.path().join("twin.p8");
        std::fs::hard_link(&good, &twin).unwrap();
        assert!(load(&twin).is_none(), "a hard-linked key file");
    }

    #[test]
    fn the_apns_loader_refuses_bad_settings() {
        let dir = tempfile::tempdir().unwrap();
        let pem = rcgen::KeyPair::generate().unwrap().serialize_pem();
        let path = key_file(dir.path(), "k.p8", pem.as_bytes(), 0o600);
        let with = |env: Option<&str>, key: Option<&str>, team: Option<&str>| {
            Apns::load(
                &path,
                env.map(str::to_owned),
                key.map(str::to_owned),
                team.map(str::to_owned),
            )
        };
        assert!(with(Some("production"), Some("ABCDE12345"), Some("ABCDE12345")).is_some());
        assert!(with(Some("staging"), Some("ABCDE12345"), Some("ABCDE12345")).is_none());
        assert!(with(None, Some("ABCDE12345"), Some("ABCDE12345")).is_none());
        assert!(with(Some("sandbox"), Some("short"), Some("ABCDE12345")).is_none());
        assert!(with(Some("sandbox"), Some("abcde12345"), Some("ABCDE12345")).is_none());
        assert!(with(Some("sandbox"), Some("ABCDE12345"), None).is_none());
    }

    #[test]
    fn push_contains_only_the_generic_alert_and_the_enrolled_apple_destination() {
        let pem = rcgen::KeyPair::generate().unwrap().serialize_pem();
        let sender = Apns {
            client: Client::builder().no_proxy().build().unwrap(),
            environment: AlertEnvironment::Sandbox,
            key: EncodingKey::from_ec_pem(pem.as_bytes()).unwrap(),
            key_id: "TESTKEY123".to_string(),
            team_id: "TESTTEAM12".to_string(),
            jwt: Mutex::new(None),
            wake: Arc::new(Notify::new()),
        };
        let pending = PendingAlert {
            device_id: "paired-local-id".to_owned(),
            registration: PushRegistration {
                token: "abcd".to_owned(),
                environment: AlertEnvironment::Sandbox,
            },
            generation: uuid::Uuid::new_v4().to_string(),
        };
        let request = sender.request(&pending).unwrap().build().unwrap();
        assert_eq!(
            request.url().as_str(),
            "https://api.sandbox.push.apple.com/3/device/abcd"
        );
        assert_eq!(request.headers()["apns-topic"], "ai.permagent.ios");
        assert_eq!(request.headers()["apns-id"], pending.generation);
        assert_eq!(request.headers()["apns-push-type"], "alert");
        assert!(request.headers()["authorization"]
            .to_str()
            .unwrap()
            .starts_with("Bearer "));
        let body: serde_json::Value =
            serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(
            body,
            serde_json::json!({"aps":{"alert":{"title":"Permagent","body":"You have a conversation update."}}})
        );
    }
}
