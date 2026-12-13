//! Owner-enrolled home media gateway. The daemon and the CLI share discovery and transport.
use super::{paths::Paths, secure_fs};
use anyhow::{bail, ensure, Context, Result};
use reqwest::{Client, RequestBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs::OpenOptions,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};
use url::Url;
use uuid::Uuid;

const MAX_BYTES: usize = 1_100_000;
const TOOLS: &[(&str, &str)] = &[
    ("library", "List or search the household library."),
    (
        "check_library",
        "Check whether a particular title or edition is available.",
    ),
    (
        "request",
        "Request a specific title or selected release for the household.",
    ),
    (
        "job_status",
        "Check the state of a previously confirmed household job.",
    ),
    ("search_releases", "Search for release choices by title."),
];

pub fn checked_endpoint(endpoint: &str) -> Result<Url> {
    let url = Url::parse(endpoint)?;
    ensure!(
        url.scheme() == "https"
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "enter an HTTPS URL without credentials, query or fragment"
    );
    Ok(url)
}

pub fn valid_scoped_token(value: &str) -> bool {
    (32..=150).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

// A relay owns both its delivery secret and, in older installs, the binding journal.
#[cfg(unix)]
fn relay_file(dir: &Path, name: &str) -> Result<std::fs::File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let uid = unsafe { libc::geteuid() };
    let meta = std::fs::symlink_metadata(dir)?;
    ensure!(
        dir.canonicalize()? == dir
            && meta.is_dir()
            && meta.uid() == uid
            && meta.mode() & 0o077 == 0,
        "relay directory must be owned by the hub account with mode 0700"
    );
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join(name))?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.uid() == uid && meta.mode() & 0o077 == 0 && meta.nlink() == 1,
        "relay file must be owned by the hub account with mode 0600"
    );
    Ok(file)
}

#[cfg(unix)]
pub fn verify_legacy_relay_journal(dir: &Path) -> Result<()> {
    relay_file(dir, "events.sqlite")?;
    Ok(())
}

#[cfg(unix)]
pub fn relay_token(dir: &Path) -> Result<String> {
    let mut raw = String::new();
    relay_file(dir, "native-events-token")?
        .take(162)
        .read_to_string(&mut raw)?;
    ensure!(
        raw.len() <= 161 && valid_scoped_token(raw.trim()),
        "invalid relay token"
    );
    Ok(raw.trim().to_owned())
}

#[cfg(not(unix))]
pub fn relay_token(_: &Path) -> Result<String> {
    bail!("local milestone relays require a macOS or Linux hub")
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Enrollment {
    Disabled,
    PrivateMedia(MediaGateway),
}

impl Enrollment {
    pub fn load() -> Result<Option<Self>> {
        Self::read(&Paths::in_config_dir("home-server/connection.json"))
    }

    fn read(path: &Path) -> Result<Option<Self>> {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = match options.open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let meta = file.metadata()?;
        ensure!(meta.is_file(), "expected a home server profile file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(
                meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
                "home server profile must be private to the hub account"
            );
        }
        let mut bytes = Vec::new();
        file.take(65537).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 65536, "home server profile too large");
        let profile: Self =
            serde_json::from_slice(&bytes).context("invalid home server profile")?;
        if let Self::PrivateMedia(gateway) = &profile {
            Uuid::parse_str(&gateway.id).context("invalid home server connection ID")?;
        }
        Ok(Some(profile))
    }

    pub fn save(&self) -> Result<()> {
        let dir = Paths::in_config_dir("home-server");
        secure_fs::ensure_private_dir(&dir)?;
        let bytes = serde_json::to_vec(self)?;
        ensure!(bytes.len() <= 65536, "home server profile too large");
        Ok(secure_fs::write_private_file(
            &dir.join("connection.json"),
            &bytes,
        )?)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MediaGateway {
    pub id: String,
    endpoint: String,
    bearer: String,
    ca_pem: Option<String>,
    #[serde(default)]
    pub events_vault: Option<PathBuf>,
}

impl MediaGateway {
    pub fn new(endpoint: String, bearer: String, ca_pem: Option<String>) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            endpoint,
            bearer,
            ca_pem,
            events_vault: None,
        }
    }

    fn base_url(&self) -> Result<Url> {
        let mut url = checked_endpoint(&self.endpoint)?;
        if !url.path().ends_with('/') {
            url.path_segments_mut()
                .map_err(|_| anyhow::anyhow!("invalid API path"))?
                .push("");
        }
        Ok(url)
    }

    pub fn enrolled_relay_token(&self) -> Result<String> {
        let token = relay_token(
            self.events_vault
                .as_deref()
                .context("no milestone relay enrolled")?,
        )?;
        ensure!(
            token != self.bearer,
            "use a separate token for the milestone relay"
        );
        Ok(token)
    }

    pub fn playback_origin(&self) -> Result<String> {
        Ok(self.base_url()?.origin().ascii_serialization())
    }

    pub fn connect(&self) -> Result<MediaClient> {
        let url = self.base_url()?;
        ensure!(
            !self.bearer.is_empty()
                && self.bearer.len() <= 4096
                && self.bearer.bytes().all(|b| b.is_ascii_graphic()),
            "invalid home server bearer credential"
        );
        let mut builder = Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(12));
        if let Some(pem) = &self.ca_pem {
            builder = builder.tls_certs_only([reqwest::Certificate::from_pem(pem.as_bytes())?]);
        }
        Ok(MediaClient {
            url,
            client: builder.build()?,
            bearer: self.bearer.clone(),
        })
    }
}

pub struct MediaClient {
    url: Url,
    client: Client,
    bearer: String,
}

impl MediaClient {
    pub fn endpoint(&self) -> &Url {
        &self.url
    }

    async fn receipt(&self, request: RequestBuilder) -> Result<Value> {
        let mut response = request.bearer_auth(&self.bearer).send().await?;
        ensure!(
            response.status().is_success(),
            "home server returned HTTP {}",
            response.status()
        );
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                chunk.len() <= MAX_BYTES - bytes.len(),
                "home server response too large"
            );
            bytes.extend_from_slice(&chunk);
        }
        let receipt: Value = serde_json::from_slice(&bytes)?;
        ensure!(
            receipt["ok"] == true,
            "home server did not confirm the operation"
        );
        Ok(receipt)
    }

    pub async fn schemas(&self) -> Result<Vec<Value>> {
        let receipt = self
            .receipt(self.client.get(self.url.join("schema")?))
            .await?;
        let schema = &receipt["result"];
        ensure!(schema["version"] == 1, "unsupported home media API version");
        let mut tools = Vec::new();
        for &(name, description) in TOOLS {
            if let Some(tool) = schema["tools"].get(format!("media.{name}")) {
                if name == "request" && tool["idempotency_required"] != true {
                    continue;
                }
                ensure!(
                    tool["input"]["type"] == "object",
                    "invalid schema for media.{name}"
                );
                tools.push(
                    json!({"type":"function","function":{"name":format!("media_{name}"),
                    "description":description,"parameters":tool["input"]}}),
                );
            }
        }
        ensure!(
            !tools.is_empty(),
            "server advertised no supported private media tools"
        );
        Ok(tools)
    }

    pub async fn call(
        &self,
        name: &str,
        arguments: &serde_json::Map<String, Value>,
        session: &str,
        turn: &str,
    ) -> Result<Value> {
        use sha2::{Digest, Sha256};
        let Some(name) = name
            .strip_prefix("media_")
            .filter(|n| TOOLS.iter().any(|(t, _)| t == n))
        else {
            bail!("unsupported home media tool");
        };
        let url = self.url.join(&format!("tools/media.{name}"))?;
        let mut request = self
            .client
            .post(url)
            .json(&json!({"arguments":arguments,"conversation_id":session}));
        if name == "request" {
            let key = Sha256::digest(serde_json::to_vec(&(session, name, turn))?);
            request = request.header("Idempotency-Key", hex::encode(key));
        }
        self.receipt(request).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_is_https_with_no_embedded_credentials_or_query() {
        for bad in [
            "http://home.test/api",
            "https://user:secret@home.test/api",
            "https://home.test/api?key=secret",
            "https://home.test/api#fragment",
        ] {
            assert!(MediaGateway::new(bad.into(), "test".into(), None)
                .base_url()
                .is_err());
        }
        let gateway = MediaGateway::new(
            "https://home.test:8443/custom/v1".into(),
            "test".into(),
            None,
        );
        assert_eq!(
            gateway.base_url().unwrap().join("schema").unwrap().as_str(),
            "https://home.test:8443/custom/v1/schema"
        );
        assert_eq!(gateway.playback_origin().unwrap(), "https://home.test:8443");
    }

    #[cfg(unix)]
    #[test]
    fn explicit_profiles_fail_closed_on_malformed_loose_or_linked_files() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("connection.json");
        assert!(Enrollment::read(&path).unwrap().is_none());
        secure_fs::write_private_file(&path, b"{}").unwrap();
        assert!(Enrollment::read(&path).is_err());
        secure_fs::write_private_file(&path, br#"{"kind":"disabled"}"#).unwrap();
        assert!(matches!(
            Enrollment::read(&path),
            Ok(Some(Enrollment::Disabled))
        ));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Enrollment::read(&path).is_err());
        let link = dir.path().join("link");
        symlink(path, &link).unwrap();
        assert!(Enrollment::read(&link).is_err());
    }
}
