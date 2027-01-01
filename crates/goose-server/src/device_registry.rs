//! Per-device pairing tokens (#628) — the device registry.
//!
//! Follow-up to #625's hub-and-spoke v1, where every companion shared the ONE
//! `daemon_token`. This registry gives each paired client its own bearer token
//! so the daemon can tell devices apart (name, last-seen) and revoke a single
//! lost device without rotating the master token and re-pairing everything.
//!
//! Storage: `~/.permagent/secrets/device_tokens.json` — the same axis as
//! `daemon_token.json` (0600 secure_fs file, atomic writes), deliberately NOT
//! a Spectral table: this is credential material and belongs in `secrets/`,
//! and a JSON file avoids schema-migration-class work for a handful of rows.
//! Only SHA-256 hashes of tokens are persisted; the raw token value exists
//! exactly once — in the pairing response shown to the new device.
//!
//! Pairing flow (one-time claim codes): the hub mints a short-lived, single-use
//! claim code (`POST /api/devices/pair`, bearer-protected). The pairing URL
//! carries `#claim=<code>`; on first load the companion exchanges it
//! (`POST /pair/claim`, public — the device has no credential yet) for a fresh
//! device token. The URL therefore stops being a forever-secret: after one
//! claim (or expiry) it is inert.
//!
//! Last-seen: updated in memory on every authenticated device request, but
//! persisted at most once per `LAST_SEEN_PERSIST_INTERVAL` per device so the
//! auth hot path never turns into a write-per-request.
//!
//! Approval keys: a phone may enrol a P-256 public key while it claims, proving
//! it read the secret off the Mac's screen. Nothing else sets or replaces one.

mod media_alerts;
use media_alerts::MediaAlerts;
pub(crate) use media_alerts::{AlertEnvironment, PendingAlert, PushRegistration};

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use p256::ecdsa::VerifyingKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::middleware::approval::{base64url, enrolment_proof_ok, parse_approval_key};

/// How long a minted claim code stays exchangeable.
pub const CLAIM_CODE_TTL: Duration = Duration::from_secs(10 * 60);

/// Minimum interval between persisted last-seen writes for one device.
const LAST_SEEN_PERSIST_INTERVAL: Duration = Duration::from_secs(60);

/// What a device credential may do. Absent in pre-watch registries, so serde
/// defaults old rows to [`DeviceScope::Full`] (the behaviour they always had).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeviceScope {
    /// An ordinary paired device: every bearer-protected route.
    #[default]
    Full,
    /// A standalone-watch credential: the `/voice` socket and nothing else.
    /// It is NEVER accepted by [`DeviceRegistry::verify`], so no other route
    /// (HTTP, SSE, `/events`) can be reached with it.
    VoiceOnly,
}

/// Lifetime of a minted watch credential.
pub const VOICE_CREDENTIAL_TTL_DAYS: i64 = 30;

/// Longest an approval challenge stays usable.
pub const APPROVAL_NONCE_TTL: Duration = Duration::from_secs(120);

/// Open challenges one device may hold; the oldest is dropped.
const APPROVAL_NONCE_MAX: usize = 8;

/// A phone's enrolled approval public key, as it sent it. `Debug` hides it.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
struct ApprovalKey(String);

impl std::fmt::Debug for ApprovalKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApprovalKey(hidden)")
    }
}

/// A persisted device record. `token_hash` is the SHA-256 (hex) of the bearer
/// token — the raw token is never stored anywhere.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceRecord {
    pub id: String,
    pub name: String,
    pub token_hash: String,
    /// RFC 3339 creation timestamp.
    pub created: String,
    /// RFC 3339 timestamp of the most recent authenticated request, if any.
    pub last_seen: Option<String>,
    pub revoked: bool,
    #[serde(default)]
    pub scope: DeviceScope,
    /// RFC 3339 expiry; `None` = does not expire (ordinary devices).
    #[serde(default)]
    pub expires_at: Option<String>,
    /// `voice_only`: the one shared conversation this credential is bound to.
    /// `None` until provisioned or first bound.
    #[serde(default)]
    pub conversation_id: Option<String>,
    /// `voice_only`: the full-scope device (the phone) that minted it.
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "MediaAlerts::is_empty")]
    media_alerts: MediaAlerts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    approval_key: Option<ApprovalKey>,
}

/// The wire-safe projection of a device: everything EXCEPT the token hash.
/// List endpoints must never echo credential material (not even hashes).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DeviceView {
    pub id: String,
    pub name: String,
    pub created: String,
    pub last_seen: Option<String>,
    pub revoked: bool,
    pub scope: DeviceScope,
    pub expires_at: Option<String>,
    pub conversation_id: Option<String>,
    pub parent_id: Option<String>,
}

impl From<&DeviceRecord> for DeviceView {
    fn from(r: &DeviceRecord) -> Self {
        DeviceView {
            id: r.id.clone(),
            name: r.name.clone(),
            created: r.created.clone(),
            last_seen: r.last_seen.clone(),
            revoked: r.revoked,
            scope: r.scope,
            expires_at: r.expires_at.clone(),
            conversation_id: r.conversation_id.clone(),
            parent_id: r.parent_id.clone(),
        }
    }
}

/// What `/voice` learns from a valid `voice_only` credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceCredential {
    pub id: String,
    pub name: String,
    pub conversation_id: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StoredRegistry {
    devices: Vec<DeviceRecord>,
}

/// A minted-but-unclaimed pairing code. In-memory only: a daemon restart voids
/// pending codes, which is the safe failure mode.
struct PendingClaim {
    code: String,
    name: String,
    expires_at: Instant,
    /// Shown on the Mac with the code and never sent back.
    secret: [u8; 32],
}

/// What the Mac shows to start a pairing. No `Debug`: it holds the secret.
pub struct NewClaim {
    pub code: String,
    /// 32 random bytes, base64url.
    pub secret: String,
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

pub struct DeviceRegistry {
    path: PathBuf,
    /// std (not tokio) lock: every critical section is short and sync, and the
    /// verify path is called from sync contexts (WS upgrades) too.
    devices: Mutex<Vec<DeviceRecord>>,
    pending: Mutex<Vec<PendingClaim>>,
    /// Per-device throttle clock for persisted last-seen writes.
    last_persist: Mutex<HashMap<String, Instant>>,
    /// A corrupt or unreadable existing registry must not be silently replaced
    /// with an empty one by the next pairing/revocation request.
    load_error: Option<String>,
    /// Open approval challenges per device, oldest first. In memory only.
    nonces: Mutex<HashMap<String, Vec<(String, Instant)>>>,
    /// Bumped on each revocation, so an open stream looks again. A watch
    /// cannot lag the way a broadcast can.
    revocations: tokio::sync::watch::Sender<u64>,
}

#[allow(dead_code)]
#[derive(Debug)]
pub enum RegistryMutationError {
    Persistence(io::Error),
    Unavailable(String),
}

fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// N random bytes, hex-encoded (same primitive as `load_or_create_daemon_token`).
fn random_hex<const N: usize>() -> String {
    let buf: [u8; N] = rand::random();
    hex::encode(buf)
}

impl DeviceRegistry {
    /// Load the registry from `path`. A missing file is a fresh registry.
    /// Malformed or unreadable existing state fails closed for device tokens
    /// and blocks writes, so a later mutation cannot overwrite recoverable data.
    pub fn load(path: PathBuf) -> Self {
        let (devices, load_error) = match std::fs::read_to_string(&path) {
            Ok(contents) => match serde_json::from_str::<StoredRegistry>(&contents) {
                Ok(stored) => (stored.devices, None),
                Err(e) => {
                    tracing::warn!(
                        target: "permagentd::auth",
                        "device_tokens.json is malformed ({e}); starting with an empty device registry"
                    );
                    (Vec::new(), Some(format!("malformed device registry: {e}")))
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => (Vec::new(), None),
            Err(e) => {
                tracing::error!(target: "permagentd::auth", "read device_tokens.json: {e}; device credentials disabled");
                (
                    Vec::new(),
                    Some(format!("cannot read device registry: {e}")),
                )
            }
        };
        tracing::info!(
            target: "permagentd::auth",
            "Device registry loaded: {} device(s) from {}",
            devices.len(),
            path.display()
        );
        Self {
            path,
            devices: Mutex::new(devices),
            pending: Mutex::new(Vec::new()),
            last_persist: Mutex::new(HashMap::new()),
            load_error,
            nonces: Mutex::new(HashMap::new()),
            revocations: tokio::sync::watch::Sender::new(0),
        }
    }

    /// The default on-disk location, beside `daemon_token.json`.
    pub fn default_path() -> PathBuf {
        permagent::config::paths::Paths::data_dir()
            .join("secrets")
            .join("device_tokens.json")
    }

    /// Persist a candidate snapshot (0600, atomic). Callers publish it to
    /// memory only after this succeeds; failed mutations are never reported as
    /// successful.
    fn persist(&self, devices: &[DeviceRecord]) -> Result<(), RegistryMutationError> {
        if let Some(error) = &self.load_error {
            return Err(RegistryMutationError::Unavailable(error.clone()));
        }
        let stored = StoredRegistry {
            devices: devices.to_vec(),
        };
        let json = match serde_json::to_string_pretty(&stored) {
            Ok(j) => j,
            Err(e) => {
                tracing::error!(target: "permagentd::auth", "serialize device registry: {e}");
                return Err(RegistryMutationError::Unavailable(format!(
                    "serialize device registry: {e}"
                )));
            }
        };
        if let Some(parent) = self.path.parent() {
            if let Err(e) = permagent::config::secure_fs::ensure_private_dir(parent) {
                tracing::error!(target: "permagentd::auth", "create secrets dir: {e}");
                return Err(RegistryMutationError::Persistence(e));
            }
        }
        if let Err(e) =
            permagent::config::secure_fs::write_private_file(&self.path, json.as_bytes())
        {
            tracing::error!(target: "permagentd::auth", "write device_tokens.json: {e} — registry mutation not committed");
            return Err(RegistryMutationError::Persistence(e));
        }
        Ok(())
    }

    /// Mint a one-time claim code for a device named `name`. The code (not a
    /// token) rides the pairing URL; it expires after [`CLAIM_CODE_TTL`] and
    /// is consumed on first exchange.
    pub fn create_claim(&self, name: &str) -> NewClaim {
        let secret: [u8; 32] = rand::random();
        let code = random_hex::<16>(); // 128-bit
        let now = Instant::now();
        let mut pending = self.pending.lock().unwrap();
        pending.retain(|c| c.expires_at > now);
        pending.push(PendingClaim {
            code: code.clone(),
            name: name.to_string(),
            expires_at: now + CLAIM_CODE_TTL,
            secret,
        });
        NewClaim {
            code,
            secret: base64url(&secret),
            expires_at: chrono::Utc::now() + CLAIM_CODE_TTL,
        }
    }

    /// Exchange a claim code for a fresh device token. Single-use: the code is
    /// removed whether or not it turned out to be expired. Returns the ONE
    /// place the raw token ever exists.
    ///
    /// `approval` is `(approval_key, approval_key_proof)`. A wrong one still
    /// pairs, without a key; the last value says whether the key was stored.
    pub fn claim(
        &self,
        code: &str,
        approval: Option<(&str, &str)>,
    ) -> Result<Option<(String, DeviceView, bool)>, RegistryMutationError> {
        let (name, secret) = {
            let mut pending = self.pending.lock().unwrap();
            // Constant-time scan: compare against every pending code without
            // early exit, then act on the found index.
            let mut found: Option<usize> = None;
            for (i, c) in pending.iter().enumerate() {
                let eq: bool =
                    subtle::ConstantTimeEq::ct_eq(c.code.as_bytes(), code.as_bytes()).into();
                if eq && found.is_none() {
                    found = Some(i);
                }
            }
            let Some(idx) = found else { return Ok(None) };
            let entry = pending.remove(idx);
            if entry.expires_at <= Instant::now() {
                return Ok(None);
            }
            (entry.name, entry.secret)
        };
        let key = approval.and_then(|(key, proof)| {
            (enrolment_proof_ok(&secret, code, key, proof) && parse_approval_key(key).is_some())
                .then(|| ApprovalKey(key.to_string()))
        });
        let enrolled = key.is_some();
        self.add_device(&name, key)
            .map(|(token, view)| Some((token, view, enrolled)))
    }

    /// Register a new device and mint its token directly, without an approval
    /// key (tests). Returns `(raw_token, view)` — the raw token is shown once
    /// and never stored.
    #[allow(dead_code)] // the binary pairs through `claim`; the library's tests use this
    pub fn pair(&self, name: &str) -> Result<(String, DeviceView), RegistryMutationError> {
        self.add_device(name, None)
    }

    fn add_device(
        &self,
        name: &str,
        approval_key: Option<ApprovalKey>,
    ) -> Result<(String, DeviceView), RegistryMutationError> {
        let token = random_hex::<32>(); // same 256-bit strength as the daemon token
        let record = DeviceRecord {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.to_string(),
            token_hash: hash_token(&token),
            created: chrono::Utc::now().to_rfc3339(),
            last_seen: None,
            revoked: false,
            scope: DeviceScope::Full,
            expires_at: None,
            conversation_id: None,
            parent_id: None,
            media_alerts: MediaAlerts::default(),
            approval_key,
        };
        let view = DeviceView::from(&record);
        let mut devices = self.devices.lock().unwrap();
        let mut candidate = devices.clone();
        candidate.push(record);
        self.persist(&candidate)?;
        *devices = candidate;
        Ok((token, view))
    }

    /// All devices (revoked included — the UI shows them as revoked), newest
    /// first. Never contains token material.
    pub fn list(&self) -> Vec<DeviceView> {
        let mut views: Vec<DeviceView> = self
            .devices
            .lock()
            .unwrap()
            .iter()
            .map(DeviceView::from)
            .collect();
        views.sort_by(|a, b| b.created.cmp(&a.created));
        views
    }

    /// Look up a device by id. Used by the voice socket to name the caller
    /// ("iPhone") after auth returns only the id.
    pub fn get(&self, id: &str) -> Option<DeviceView> {
        let devices = self.devices.lock().unwrap();
        devices.iter().find(|d| d.id == id).map(DeviceView::from)
    }

    /// Rename a device. Returns the updated view, or None if unknown.
    pub fn rename(
        &self,
        id: &str,
        new_name: &str,
    ) -> Result<Option<DeviceView>, RegistryMutationError> {
        let mut devices = self.devices.lock().unwrap();
        let mut candidate = devices.clone();
        let Some(record) = candidate.iter_mut().find(|d| d.id == id) else {
            return Ok(None);
        };
        record.name = new_name.to_string();
        let view = DeviceView::from(&*record);
        self.persist(&candidate)?;
        *devices = candidate;
        Ok(Some(view))
    }

    /// Revoke a device's token. Persisted immediately (revocation must survive
    /// a crash). Idempotent. Returns the updated view, or None if unknown.
    pub fn revoke(&self, id: &str) -> Result<Option<DeviceView>, RegistryMutationError> {
        let mut devices = self.devices.lock().unwrap();
        let mut candidate = devices.clone();
        let Some(record) = candidate.iter_mut().find(|d| d.id == id) else {
            return Ok(None);
        };
        record.revoked = true;
        record.media_alerts = MediaAlerts::default();
        let view = DeviceView::from(&*record);
        // A phone's watch credentials die with the phone.
        for child in candidate
            .iter_mut()
            .filter(|d| d.parent_id.as_deref() == Some(id))
        {
            child.revoked = true;
        }
        self.persist(&candidate)?;
        *devices = candidate;
        self.revocations.send_modify(|count| *count += 1);
        Ok(Some(view))
    }

    /// Returns once device `id` may no longer read; never for `None`, the Mac.
    pub async fn until_revoked(&self, id: Option<&str>) {
        let Some(id) = id else {
            return std::future::pending().await;
        };
        // Subscribed before the first look: a revocation in between is seen.
        let mut changes = self.revocations.subscribe();
        while self
            .devices
            .lock()
            .unwrap()
            .iter()
            .any(|d| d.id == id && !d.revoked)
        {
            if changes.changed().await.is_err() {
                return;
            }
        }
    }

    /// Whether `provided` is the token of a device that was revoked, so that
    /// its refusal can say so.
    pub fn was_revoked(&self, provided: &str) -> bool {
        let hash = hash_token(provided);
        self.devices.lock().unwrap().iter().fold(false, |found, d| {
            let eq: bool =
                subtle::ConstantTimeEq::ct_eq(d.token_hash.as_bytes(), hash.as_bytes()).into();
            found | (eq && d.revoked)
        })
    }

    /// Check `provided` against every non-revoked device token. Constant-time:
    /// the provided value is hashed once (fixed-length digest), then compared
    /// with `subtle::ct_eq` against EVERY candidate — no early exit — so
    /// neither token bytes nor the matching position leak through timing.
    /// Returns the matching device id.
    pub fn verify(&self, provided: &str) -> Option<String> {
        let provided_hash = hash_token(provided);
        let devices = self.devices.lock().unwrap();
        let mut matched: Option<String> = None;
        for d in devices.iter() {
            let eq: bool =
                subtle::ConstantTimeEq::ct_eq(d.token_hash.as_bytes(), provided_hash.as_bytes())
                    .into();
            // Full scope only: a `voice_only` credential must not authenticate
            // ANY route through this shared core.
            if eq && !d.revoked && d.scope == DeviceScope::Full && matched.is_none() {
                matched = Some(d.id.clone());
            }
        }
        matched
    }

    /// Mint a `voice_only` credential for the watch of full-scope device
    /// `parent_id` (a phone). Rotation: any earlier active watch credential of
    /// the same parent is revoked. Returns `(raw_token, view)`; the raw token
    /// is shown once and only its hash is stored. `None` if the parent is
    /// unknown, revoked, or not itself full scope (a watch cannot mint).
    pub fn mint_voice_credential(
        &self,
        parent_id: &str,
        conversation_id: Option<&str>,
        ttl: chrono::Duration,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<Option<(String, DeviceView)>, RegistryMutationError> {
        let mut devices = self.devices.lock().unwrap();
        let mut candidate = devices.clone();
        let Some(parent_name) = candidate
            .iter()
            .find(|d| d.id == parent_id && !d.revoked && d.scope == DeviceScope::Full)
            .map(|parent| parent.name.clone())
        else {
            return Ok(None);
        };
        let name = format!("{parent_name} Watch");
        for old in candidate
            .iter_mut()
            .filter(|d| d.parent_id.as_deref() == Some(parent_id) && !d.revoked)
        {
            old.revoked = true;
        }
        let token = random_hex::<32>();
        let record = DeviceRecord {
            id: uuid::Uuid::new_v4().to_string(),
            name,
            token_hash: hash_token(&token),
            created: now.to_rfc3339(),
            last_seen: None,
            revoked: false,
            scope: DeviceScope::VoiceOnly,
            expires_at: Some((now + ttl).to_rfc3339()),
            conversation_id: conversation_id
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(str::to_string),
            parent_id: Some(parent_id.to_string()),
            media_alerts: MediaAlerts::default(),
            approval_key: None,
        };
        let view = DeviceView::from(&record);
        candidate.push(record);
        self.persist(&candidate)?;
        *devices = candidate;
        Ok(Some((token, view)))
    }

    /// Check `provided` against `voice_only` credentials ONLY. Constant-time
    /// scan (no early exit). Rejects revoked, expired, and orphaned (parent
    /// revoked or gone) credentials.
    pub fn verify_voice(
        &self,
        provided: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Option<VoiceCredential> {
        let provided_hash = hash_token(provided);
        let devices = self.devices.lock().unwrap();
        let mut matched: Option<&DeviceRecord> = None;
        for d in devices.iter() {
            let eq: bool =
                subtle::ConstantTimeEq::ct_eq(d.token_hash.as_bytes(), provided_hash.as_bytes())
                    .into();
            if eq && d.scope == DeviceScope::VoiceOnly && matched.is_none() {
                matched = Some(d);
            }
        }
        let d = matched?;
        Self::voice_record_valid(&devices, d, now).then(|| VoiceCredential {
            id: d.id.clone(),
            name: d.name.clone(),
            conversation_id: d.conversation_id.clone(),
        })
    }

    /// Is the (already authenticated) voice credential `id` still valid?
    /// Used to cut live sockets after revocation or expiry.
    pub fn voice_credential_valid(&self, id: &str, now: chrono::DateTime<chrono::Utc>) -> bool {
        let devices = self.devices.lock().unwrap();
        devices
            .iter()
            .find(|d| d.id == id && d.scope == DeviceScope::VoiceOnly)
            .is_some_and(|d| Self::voice_record_valid(&devices, d, now))
    }

    fn voice_record_valid(
        devices: &[DeviceRecord],
        d: &DeviceRecord,
        now: chrono::DateTime<chrono::Utc>,
    ) -> bool {
        if d.revoked {
            return false;
        }
        let unexpired = d
            .expires_at
            .as_deref()
            .and_then(|e| chrono::DateTime::parse_from_rfc3339(e).ok())
            .is_some_and(|e| e.with_timezone(&chrono::Utc) > now);
        let parent_ok = d.parent_id.as_deref().is_some_and(|pid| {
            devices
                .iter()
                .any(|p| p.id == pid && !p.revoked && p.scope == DeviceScope::Full)
        });
        unexpired && parent_ok
    }

    /// Bind an unbound voice credential to `conversation_id` (first use), or
    /// confirm it is already bound to exactly that id. Persisted.
    pub fn bind_conversation(
        &self,
        id: &str,
        conversation_id: &str,
    ) -> Result<bool, RegistryMutationError> {
        let mut devices = self.devices.lock().unwrap();
        let mut candidate = devices.clone();
        let Some(record) = candidate
            .iter_mut()
            .find(|d| d.id == id && d.scope == DeviceScope::VoiceOnly)
        else {
            return Ok(false);
        };
        match record.conversation_id.as_deref() {
            Some(bound) => Ok(bound == conversation_id),
            None => {
                record.conversation_id = Some(conversation_id.to_string());
                self.persist(&candidate)?;
                *devices = candidate;
                Ok(true)
            }
        }
    }

    /// The approval key of a live full-scope device, if it enrolled one.
    pub(crate) fn approval_key(&self, id: &str) -> Option<VerifyingKey> {
        let devices = self.devices.lock().unwrap();
        devices
            .iter()
            .find(|d| d.id == id && !d.revoked && d.scope == DeviceScope::Full)
            .and_then(|d| d.approval_key.as_ref())
            .and_then(|key| parse_approval_key(&key.0))
    }

    /// A one-time challenge for a device that can approve; `None` for any other.
    pub fn issue_approval_nonce(&self, id: &str, now: Instant) -> Option<String> {
        self.approval_key(id)?;
        let bytes: [u8; 32] = rand::random();
        let nonce = base64url(&bytes);
        let mut nonces = self.nonces.lock().unwrap();
        let open = nonces.entry(id.to_string()).or_default();
        if open.len() >= APPROVAL_NONCE_MAX {
            open.remove(0);
        }
        open.push((nonce.clone(), now + APPROVAL_NONCE_TTL));
        Some(nonce)
    }

    /// Spend `nonce`: true once, for the device it was issued to, while fresh.
    pub fn consume_approval_nonce(&self, id: &str, nonce: &str, now: Instant) -> bool {
        let mut nonces = self.nonces.lock().unwrap();
        let Some(open) = nonces.get_mut(id) else {
            return false;
        };
        let Some(index) = open.iter().position(|(n, _)| n == nonce) else {
            return false;
        };
        open.remove(index).1 > now
    }

    /// Record an authenticated request from device `id`. In-memory always;
    /// persisted at most once per [`LAST_SEEN_PERSIST_INTERVAL`] per device so
    /// the auth hot path stays cheap.
    pub fn touch(&self, id: &str) {
        let now_ts = chrono::Utc::now().to_rfc3339();
        let should_persist = {
            let mut clock = self.last_persist.lock().unwrap();
            match clock.get(id) {
                Some(last) if last.elapsed() < LAST_SEEN_PERSIST_INTERVAL => false,
                _ => {
                    clock.insert(id.to_string(), Instant::now());
                    true
                }
            }
        };
        let mut devices = self.devices.lock().unwrap();
        if let Some(record) = devices.iter_mut().find(|d| d.id == id) {
            record.last_seen = Some(now_ts);
            if should_persist {
                if let Err(error) = self.persist(&devices) {
                    tracing::debug!(target: "permagentd::auth", "last-seen update was not persisted: {error:?}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_registry() -> (tempfile::TempDir, DeviceRegistry) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("device_tokens.json");
        (dir, DeviceRegistry::load(path))
    }

    #[test]
    fn an_approval_key_never_shows_in_debug_output() {
        let record = ApprovalKey("BPublicKeyText".to_string());
        assert_eq!(format!("{record:?}"), "ApprovalKey(hidden)");
        let stored = serde_json::to_string(&record).unwrap();
        assert_eq!(stored, "\"BPublicKeyText\"");
    }

    #[test]
    fn pair_mints_token_and_stores_only_the_hash() {
        let (_dir, reg) = temp_registry();
        let (token, view) = reg.pair("iPhone").unwrap();
        assert_eq!(token.len(), 64, "256-bit hex token");
        assert_eq!(view.name, "iPhone");
        assert!(!view.revoked);

        // The raw token must not appear anywhere on disk — only its hash.
        let on_disk = std::fs::read_to_string(&reg.path).unwrap();
        assert!(
            !on_disk.contains(&token),
            "raw token must never be persisted"
        );
        assert!(on_disk.contains(&hash_token(&token)));
    }

    #[test]
    fn verify_accepts_valid_rejects_unknown_and_revoked() {
        let (_dir, reg) = temp_registry();
        let (token, view) = reg.pair("iPad").unwrap();
        assert_eq!(reg.verify(&token), Some(view.id.clone()));
        assert_eq!(reg.verify("not-a-token"), None);

        reg.revoke(&view.id).expect("device exists");
        assert_eq!(reg.verify(&token), None, "revoked token must not verify");
    }

    #[test]
    fn get_returns_the_paired_name() {
        let (_dir, reg) = temp_registry();
        let (_token, view) = reg.pair("iPhone").unwrap();
        assert_eq!(
            reg.get(&view.id).map(|v| v.name),
            Some("iPhone".to_string())
        );
        assert!(reg.get("no-such-device").is_none());
    }

    #[test]
    fn list_never_exposes_token_material() {
        let (_dir, reg) = temp_registry();
        let (token, _) = reg.pair("Laptop").unwrap();
        let listed = serde_json::to_string(&reg.list()).unwrap();
        assert!(!listed.contains(&token));
        assert!(!listed.contains(&hash_token(&token)));
        assert!(!listed.contains("token_hash"));
    }

    #[test]
    fn rename_updates_and_persists() {
        let (_dir, reg) = temp_registry();
        let (_, view) = reg.pair("Old Name").unwrap();
        let renamed = reg
            .rename(&view.id, "New Name")
            .unwrap()
            .expect("device exists");
        assert_eq!(renamed.name, "New Name");
        assert!(reg.rename("ghost", "x").unwrap().is_none());

        // Reload from disk: rename survived.
        let reloaded = DeviceRegistry::load(reg.path.clone());
        assert_eq!(reloaded.list()[0].name, "New Name");
    }

    #[test]
    fn revocation_survives_reload() {
        let (_dir, reg) = temp_registry();
        let (token, view) = reg.pair("Lost Phone").unwrap();
        reg.revoke(&view.id).unwrap();

        let reloaded = DeviceRegistry::load(reg.path.clone());
        assert_eq!(reloaded.verify(&token), None);
        assert!(reloaded.list()[0].revoked);
    }

    #[test]
    fn failed_revoke_is_not_acknowledged_or_applied_and_restart_matches_disk() {
        let (dir, mut reg) = temp_registry();
        let (token, view) = reg.pair("Lost Phone").unwrap();
        let durable_path = reg.path.clone();

        // Make the destination's parent a regular file so the atomic write
        // fails without modifying the previously committed registry.
        let blocker = dir.path().join("not-a-directory");
        std::fs::write(&blocker, b"block").unwrap();
        reg.path = blocker.join("device_tokens.json");

        assert!(matches!(
            reg.revoke(&view.id),
            Err(RegistryMutationError::Persistence(_))
        ));
        assert_eq!(reg.verify(&token), Some(view.id.clone()));
        assert!(!reg.get(&view.id).unwrap().revoked);

        let reloaded = DeviceRegistry::load(durable_path);
        assert_eq!(reloaded.verify(&token), Some(view.id.clone()));
        assert!(!reloaded.get(&view.id).unwrap().revoked);
    }

    #[test]
    fn failed_pair_never_returns_or_publishes_an_unpersisted_credential() {
        let (dir, mut reg) = temp_registry();
        let blocker = dir.path().join("not-a-directory");
        std::fs::write(&blocker, b"block").unwrap();
        reg.path = blocker.join("device_tokens.json");

        assert!(matches!(
            reg.pair("Unpersisted Phone"),
            Err(RegistryMutationError::Persistence(_))
        ));
        assert!(reg.list().is_empty());
    }

    #[test]
    fn malformed_registry_fails_closed_and_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("device_tokens.json");
        let original = b"{ not json }";
        std::fs::write(&path, original).unwrap();
        let reg = DeviceRegistry::load(path.clone());

        assert!(reg.verify("any-device-token").is_none());
        assert!(matches!(
            reg.pair("Phone"),
            Err(RegistryMutationError::Unavailable(_))
        ));
        assert_eq!(std::fs::read(path).unwrap(), original);
    }

    #[test]
    fn claim_code_is_single_use() {
        let (_dir, reg) = temp_registry();
        let code = reg.create_claim("Tablet").code;
        let (token, view, enrolled) = reg
            .claim(&code, None)
            .unwrap()
            .expect("first claim succeeds");
        assert!(!enrolled);
        assert_eq!(view.name, "Tablet");
        assert_eq!(reg.verify(&token), Some(view.id));
        assert!(
            reg.claim(&code, None).unwrap().is_none(),
            "second claim must fail"
        );
    }

    #[test]
    fn unknown_claim_code_is_rejected() {
        let (_dir, reg) = temp_registry();
        reg.create_claim("Real");
        assert!(reg.claim("0000000000000000", None).unwrap().is_none());
    }

    #[test]
    fn touch_updates_last_seen_in_memory() {
        let (_dir, reg) = temp_registry();
        let (_, view) = reg.pair("Watch").unwrap();
        assert!(reg.list()[0].last_seen.is_none());
        reg.touch(&view.id);
        assert!(reg.list()[0].last_seen.is_some());
    }

    #[test]
    fn touch_throttles_persisted_writes() {
        let (_dir, reg) = temp_registry();
        let (_, view) = reg.pair("Phone").unwrap();
        reg.touch(&view.id); // first touch: persisted (no prior clock entry)
        let first = std::fs::read_to_string(&reg.path).unwrap();
        assert!(first.contains("last_seen"));
        let seen_after_first: StoredRegistry = serde_json::from_str(&first).unwrap();
        let persisted_first = seen_after_first.devices[0].last_seen.clone();

        // Immediate second touch: in-memory updates, disk does NOT.
        std::thread::sleep(std::time::Duration::from_millis(5));
        reg.touch(&view.id);
        let second = std::fs::read_to_string(&reg.path).unwrap();
        let seen_after_second: StoredRegistry = serde_json::from_str(&second).unwrap();
        assert_eq!(
            seen_after_second.devices[0].last_seen, persisted_first,
            "second touch within the throttle window must not rewrite the file"
        );
        assert_ne!(
            reg.list()[0].last_seen,
            persisted_first,
            "in-memory moved on"
        );
    }

    #[test]
    fn malformed_file_yields_empty_registry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("device_tokens.json");
        std::fs::write(&path, "{ not json }").unwrap();
        let reg = DeviceRegistry::load(path);
        assert!(reg.list().is_empty());
    }

    #[test]
    fn missing_file_yields_empty_registry() {
        let (_dir, reg) = temp_registry();
        assert!(reg.list().is_empty());
    }

    fn ttl() -> chrono::Duration {
        chrono::Duration::days(VOICE_CREDENTIAL_TTL_DAYS)
    }

    #[test]
    fn voice_credential_is_a_separate_voice_only_identity() {
        let (_dir, reg) = temp_registry();
        let (phone_token, phone) = reg.pair("Test iPhone").unwrap();
        let now = chrono::Utc::now();
        let (watch_token, watch) = reg
            .mint_voice_credential(&phone.id, Some("conv-1"), ttl(), now)
            .unwrap()
            .expect("phone may mint");
        assert_ne!(watch_token, phone_token, "never the phone's token");
        assert_ne!(watch.id, phone.id);
        assert_eq!(watch.name, "Test iPhone Watch");
        assert_eq!(watch.scope, DeviceScope::VoiceOnly);
        assert_eq!(watch.conversation_id.as_deref(), Some("conv-1"));
        assert_eq!(watch.parent_id.as_deref(), Some(phone.id.as_str()));
        assert!(watch.expires_at.is_some());
        // Only the hash is stored.
        let on_disk = std::fs::read_to_string(&reg.path).unwrap();
        assert!(!on_disk.contains(&watch_token));
        // The general auth core refuses it; the voice core accepts it.
        assert_eq!(reg.verify(&watch_token), None);
        assert_eq!(reg.verify(&phone_token), Some(phone.id.clone()));
        let cred = reg.verify_voice(&watch_token, now).expect("valid");
        assert_eq!(cred.id, watch.id);
        // And the voice core refuses an ordinary device token.
        assert!(reg.verify_voice(&phone_token, now).is_none());
    }

    #[test]
    fn voice_credential_expires() {
        let (_dir, reg) = temp_registry();
        let (_t, phone) = reg.pair("Phone").unwrap();
        let now = chrono::Utc::now();
        let (tok, _) = reg
            .mint_voice_credential(&phone.id, None, ttl(), now)
            .unwrap()
            .expect("phone may mint");
        assert!(reg
            .verify_voice(&tok, now + chrono::Duration::days(29))
            .is_some());
        assert!(reg
            .verify_voice(&tok, now + chrono::Duration::days(31))
            .is_none());
    }

    #[test]
    fn voice_credential_revocation_direct_cascade_and_rotation() {
        let (_dir, reg) = temp_registry();
        let (_t, phone) = reg.pair("Phone").unwrap();
        let now = chrono::Utc::now();
        let (tok1, w1) = reg
            .mint_voice_credential(&phone.id, None, ttl(), now)
            .unwrap()
            .expect("phone may mint");
        // Rotation: minting again revokes the previous watch credential.
        let (tok2, w2) = reg
            .mint_voice_credential(&phone.id, None, ttl(), now)
            .unwrap()
            .expect("phone may mint");
        assert!(reg.verify_voice(&tok1, now).is_none());
        assert!(!reg.voice_credential_valid(&w1.id, now));
        assert!(reg.verify_voice(&tok2, now).is_some());
        // Direct revocation.
        reg.revoke(&w2.id).unwrap();
        assert!(reg.verify_voice(&tok2, now).is_none());
        // Revoking the phone kills a live watch credential too.
        let (tok3, w3) = reg
            .mint_voice_credential(&phone.id, None, ttl(), now)
            .unwrap()
            .expect("phone may mint");
        assert!(reg.voice_credential_valid(&w3.id, now));
        reg.revoke(&phone.id).unwrap();
        assert!(reg.verify_voice(&tok3, now).is_none());
        assert!(!reg.voice_credential_valid(&w3.id, now));
        // A revoked phone cannot mint.
        assert!(reg
            .mint_voice_credential(&phone.id, None, ttl(), now)
            .unwrap()
            .is_none());
    }

    #[test]
    fn a_watch_credential_cannot_mint_and_unknown_parent_cannot_mint() {
        let (_dir, reg) = temp_registry();
        let (_t, phone) = reg.pair("Phone").unwrap();
        let now = chrono::Utc::now();
        let (_tok, watch) = reg
            .mint_voice_credential(&phone.id, None, ttl(), now)
            .unwrap()
            .expect("phone may mint");
        assert!(reg
            .mint_voice_credential(&watch.id, None, ttl(), now)
            .unwrap()
            .is_none());
        assert!(reg
            .mint_voice_credential("no-such-device", None, ttl(), now)
            .unwrap()
            .is_none());
    }

    #[test]
    fn conversation_binds_once_and_persists_scope_across_reload() {
        let (dir, reg) = temp_registry();
        let (_t, phone) = reg.pair("Phone").unwrap();
        let now = chrono::Utc::now();
        let (tok, watch) = reg
            .mint_voice_credential(&phone.id, None, ttl(), now)
            .unwrap()
            .expect("phone may mint");
        assert!(reg.bind_conversation(&watch.id, "conv-a").unwrap());
        assert!(reg.bind_conversation(&watch.id, "conv-a").unwrap());
        assert!(!reg.bind_conversation(&watch.id, "conv-b").unwrap());
        assert!(
            !reg.bind_conversation(&phone.id, "conv-a").unwrap(),
            "full scope has no binding"
        );
        let reloaded = DeviceRegistry::load(dir.path().join("device_tokens.json"));
        let cred = reloaded.verify_voice(&tok, now).unwrap();
        assert_eq!(cred.conversation_id.as_deref(), Some("conv-a"));
        assert_eq!(reloaded.verify(&tok), None);
    }

    #[test]
    fn legacy_rows_without_scope_default_to_full() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("device_tokens.json");
        std::fs::write(
            &path,
            r#"{"devices":[{"id":"a","name":"Old","token_hash":"00","created":"2026-01-01T00:00:00Z","last_seen":null,"revoked":false}]}"#,
        )
        .unwrap();
        let reg = DeviceRegistry::load(path);
        assert_eq!(reg.list()[0].scope, DeviceScope::Full);
    }
}
