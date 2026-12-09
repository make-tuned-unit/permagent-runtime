//! Vendor balance probe (G3c): read a provider's account balance so the cost
//! ledger can be reconciled against what the vendor actually billed.
//!
//! The ledger prices each call from a local rate table; the vendor's account
//! is the ground truth. `permagent-eval balance --provider deepseek` reads the
//! balance before and after a run (see `tools/balance-snapshot.sh`) and
//! `tools/reconcile-costs.py` compares the delta with the ledger.
//!
//! Secrets: the API key is resolved from the environment
//! (`DEEPSEEK_API_KEY`) or, with `use_keyring`, from the same macOS Keychain
//! entry the harness reads (service `permagent`, account `secrets`, a JSON
//! map of secret name to value). It is held in a local only long enough to go
//! into the `Authorization` header: it is never printed, logged, stored in a
//! [`BalanceProbe`], or included in an error message.
//!
//! Outbound HTTP: `permagent-eval` has no sovereignty egress guard (it cannot
//! depend on the `permagent` crate, which depends on it), so this is a plain
//! blocking reqwest call with a 10 s timeout to a fixed vendor URL.

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// One vendor balance reading. Vendor-neutral.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BalanceProbe {
    pub provider: String,
    pub currency: String,
    pub total: f64,
    pub granted: f64,
    pub topped_up: f64,
    /// RFC 3339 UTC time the reading was taken.
    pub fetched_at: String,
    pub source_url: String,
}

/// A provider's balance endpoint and the secret that authorizes it.
struct Endpoint {
    url: &'static str,
    secret_env: &'static str,
}

/// Known balance endpoints. Never guess a URL: an id absent here is refused.
fn endpoint_for(provider: &str) -> Option<Endpoint> {
    match provider {
        // https://api-docs.deepseek.com/api/get-user-balance
        "deepseek" | "custom_deepseek" => Some(Endpoint {
            url: "https://api.deepseek.com/user/balance",
            secret_env: "DEEPSEEK_API_KEY",
        }),
        _ => None,
    }
}

/// Error text for an unknown provider; the CLI maps it to exit code 2.
pub fn unknown_provider_message(provider: &str) -> String {
    format!("no balance endpoint known for {provider}")
}

/// True when `provider` has a balance endpoint.
pub fn is_supported(provider: &str) -> bool {
    endpoint_for(provider).is_some()
}

#[derive(Debug, Deserialize)]
struct DeepSeekBalanceResponse {
    #[serde(default)]
    is_available: bool,
    #[serde(default)]
    balance_infos: Vec<DeepSeekBalanceInfo>,
}

#[derive(Debug, Deserialize)]
struct DeepSeekBalanceInfo {
    currency: String,
    // DeepSeek sends these as decimal STRINGS ("12.02"); accept numbers too.
    #[serde(deserialize_with = "num_or_str")]
    total_balance: f64,
    #[serde(default, deserialize_with = "num_or_str")]
    granted_balance: f64,
    #[serde(default, deserialize_with = "num_or_str")]
    topped_up_balance: f64,
}

fn num_or_str<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<f64, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum V {
        N(f64),
        S(String),
    }
    match V::deserialize(d)? {
        V::N(n) => Ok(n),
        V::S(s) => s.trim().parse::<f64>().map_err(serde::de::Error::custom),
    }
}

/// Parse a DeepSeek `/user/balance` body into a probe. `prefer_currency`
/// picks the entry (default USD, else the first).
pub fn parse_deepseek(
    body: &str,
    provider: &str,
    fetched_at: &str,
    source_url: &str,
) -> Result<BalanceProbe> {
    let parsed: DeepSeekBalanceResponse =
        serde_json::from_str(body).context("balance response was not the expected JSON")?;
    if parsed.balance_infos.is_empty() {
        bail!(
            "balance response carried no balance_infos (is_available={})",
            parsed.is_available
        );
    }
    let info = parsed
        .balance_infos
        .iter()
        .find(|i| i.currency.eq_ignore_ascii_case("USD"))
        .unwrap_or(&parsed.balance_infos[0]);
    Ok(BalanceProbe {
        provider: provider.to_string(),
        currency: info.currency.clone(),
        total: info.total_balance,
        granted: info.granted_balance,
        topped_up: info.topped_up_balance,
        fetched_at: fetched_at.to_string(),
        source_url: source_url.to_string(),
    })
}

/// Pull one named secret out of the Keychain's JSON map. Returns an error
/// that never contains the value.
fn secret_from_keychain(name: &str) -> Result<String> {
    if !cfg!(target_os = "macos") {
        bail!("--use-keyring is only supported on macOS");
    }
    let out = std::process::Command::new("security")
        .args([
            "find-generic-password",
            "-s",
            "permagent",
            "-a",
            "secrets",
            "-w",
        ])
        .output()
        .context("could not run the `security` tool")?;
    if !out.status.success() {
        bail!("keychain entry permagent/secrets could not be read");
    }
    let text = String::from_utf8(out.stdout).map_err(|_| anyhow!("keychain value not UTF-8"))?;
    let map: serde_json::Value =
        serde_json::from_str(text.trim()).map_err(|_| anyhow!("keychain value was not JSON"))?;
    map.get(name)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| anyhow!("keychain has no {name} entry"))
}

fn resolve_key(secret_env: &str, use_keyring: bool) -> Result<String> {
    if use_keyring {
        return secret_from_keychain(secret_env);
    }
    match std::env::var(secret_env) {
        Ok(v) if !v.trim().is_empty() => Ok(v),
        _ => bail!("{secret_env} is not set (pass --use-keyring to read the Keychain)"),
    }
}

/// Fetch the balance for `provider`. Unknown provider -> error whose text is
/// [`unknown_provider_message`].
pub fn probe(provider: &str, use_keyring: bool) -> Result<BalanceProbe> {
    let ep = endpoint_for(provider).ok_or_else(|| anyhow!(unknown_provider_message(provider)))?;
    let key = resolve_key(ep.secret_env, use_keyring)?;
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .context("could not build HTTP client")?;
    let resp = client
        .get(ep.url)
        .header("Accept", "application/json")
        .bearer_auth(&key)
        .send()
        // reqwest errors may embed the URL but never the Authorization header.
        .map_err(|e| anyhow!("balance request to {} failed: {}", ep.url, e.without_url()))?;
    let status = resp.status();
    let body = resp.text().context("could not read balance response")?;
    if !status.is_success() {
        bail!("balance endpoint returned HTTP {}", status.as_u16());
    }
    let fetched_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    parse_deepseek(&body, provider, &fetched_at, ep.url)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"{"is_available":true,"balance_infos":[
        {"currency":"CNY","total_balance":"80.00","granted_balance":"0.00","topped_up_balance":"80.00"},
        {"currency":"USD","total_balance":"12.02","granted_balance":"1.00","topped_up_balance":"11.02"}]}"#;

    #[test]
    fn parses_the_usd_entry_from_string_amounts() {
        let p = parse_deepseek(FIXTURE, "deepseek", "2026-10-13T00:00:00Z", "u").unwrap();
        assert_eq!(p.currency, "USD");
        assert_eq!(p.total, 12.02);
        assert_eq!(p.granted, 1.0);
        assert_eq!(p.topped_up, 11.02);
        assert_eq!(p.provider, "deepseek");
    }

    #[test]
    fn numeric_amounts_and_empty_infos() {
        let ok =
            r#"{"is_available":true,"balance_infos":[{"currency":"USD","total_balance":3.5}]}"#;
        assert_eq!(parse_deepseek(ok, "d", "t", "u").unwrap().total, 3.5);
        let empty = r#"{"is_available":false,"balance_infos":[]}"#;
        assert!(parse_deepseek(empty, "d", "t", "u").is_err());
        assert!(parse_deepseek("not json", "d", "t", "u").is_err());
    }

    #[test]
    fn unknown_provider_is_refused_without_a_request() {
        assert!(!is_supported("nonesuch"));
        let err = probe("nonesuch", false).unwrap_err().to_string();
        assert_eq!(err, "no balance endpoint known for nonesuch");
        assert!(is_supported("deepseek") && is_supported("custom_deepseek"));
    }
}
