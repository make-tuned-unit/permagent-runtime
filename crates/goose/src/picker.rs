//! Picker — an optional stock-scanning service the user already runs, as a seam.
//!
//! The scanner is a Flask service (named by `finance_scanner_url`, with no
//! default address) that owns
//! the pre-surge ranking algorithm, its backtests, its leaderboard and its
//! trade history. It is not ours to reimplement, and we do not spawn its
//! Python: it is a long-lived service with an HTTP API, so this module is an
//! HTTP client and nothing more.
//!
//! That choice removes a whole failure class before it exists. Driving a heavy
//! scan as a child process would mean owning its lifetime — process groups,
//! timeouts, orphan reaping, a scan surviving a daemon restart. Asking a
//! service to scan means the scan's lifetime is the service's problem, which
//! is where it already lived.
//!
//! ## Honesty
//!
//! The scanner is frequently NOT running. Every call here distinguishes
//! "unreachable" from "reachable and has nothing", because a stale pick
//! rendered as today's pick is worse than an empty surface — it is a
//! recommendation about a market that has since moved.

use crate::icloud;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Legacy spelling of [`FINANCE_SCANNER_URL_KEY`]; still honoured.
pub const PICKER_URL_KEY: &str = "picker_url";
/// The scanner checkout location, used only to bring the service up.
pub const PICKER_ROOT_KEY: &str = "picker_root";
/// Off until the user turns Picker on from the Finance tab. The ranked list
/// and scanner card stay hidden without this — other people should not inherit
/// someone else's stock desk.
pub const PICKER_ENABLED_KEY: &str = "picker_enabled";
/// User-supplied ticker universe. Comma, space, or newline separated.
/// When set, a scan ranks these names rather than a checkout-specific list.
pub const PICKER_UNIVERSE_KEY: &str = "picker_universe";
/// Cap so a pasted dump cannot fan out into hundreds of Yahoo + loop calls.
pub const MAX_UNIVERSE: usize = 80;

/// True only when the user has opted in. Missing key is off.
pub fn is_enabled() -> bool {
    crate::config::Config::global()
        .get_param::<bool>(PICKER_ENABLED_KEY)
        .unwrap_or(false)
}

/// Tickers the user listed. Empty means "use the scanner's own universe if it
/// is running" — never a silent default list of someone else's ideas.
pub fn universe() -> Vec<String> {
    crate::config::Config::global()
        .get_param::<String>(PICKER_UNIVERSE_KEY)
        .ok()
        .map(|s| parse_universe(&s))
        .unwrap_or_default()
}

/// Split a pasted universe into unique uppercase tickers.
pub fn parse_universe(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for token in raw.split(|c: char| c == ',' || c == ';' || c.is_whitespace()) {
        let t = token.trim().trim_start_matches('$').to_uppercase();
        if !is_ticker(&t) {
            continue;
        }
        if out.iter().any(|s| s == &t) {
            continue;
        }
        out.push(t);
        if out.len() >= MAX_UNIVERSE {
            break;
        }
    }
    out
}

fn is_ticker(s: &str) -> bool {
    let len = s.chars().count();
    if len == 0 || len > 12 {
        return false;
    }
    s.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && s.chars().any(|c| c.is_ascii_alphabetic())
}

/// Config key naming the finance scanner service. Preferred over the older
/// `picker_url` spelling, which is still honoured.
pub const FINANCE_SCANNER_URL_KEY: &str = "finance_scanner_url";

/// What every entry point says when no scanner URL is configured. The scanner
/// is an optional integration: with no URL there is no probe, no card and no
/// guessed port.
pub const NOT_CONFIGURED_MSG: &str = "The finance scanner service is not configured. \
Set `finance_scanner_url` in Settings > Services.";

/// Short: a scanner that is down should be reported as down promptly, not
/// waited on. The scan-triggering call uses its own, longer bound.
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const CALL_TIMEOUT: Duration = Duration::from_secs(20);

/// Where the scanner checkout lives, for bringing the service up. Only the
/// `picker_root` config key names it; no conventional layout is guessed.
fn picker_root() -> Option<std::path::PathBuf> {
    let configured = crate::config::Config::global()
        .get_param::<String>(PICKER_ROOT_KEY)
        .ok()?;
    let p = std::path::PathBuf::from(shellexpand::tilde(&configured).into_owned());
    p.is_dir().then_some(p)
}

/// The configured scanner base URL, or `None` when the integration is not set
/// up. Never a default port.
pub fn configured_base() -> Option<String> {
    // Unit tests must never reach a real scanner. Point them at a loopback
    // port nothing listens on (9, discard) so every call fails fast as
    // "unreachable", exactly the down-scanner path the callers already
    // handle. Tests that need scanner data parse fixtures directly
    // (`parse_trade_row`, `parse_universe`).
    #[cfg(test)]
    {
        Some("http://127.0.0.1:9".to_string())
    }
    #[cfg(not(test))]
    {
        let cfg = crate::config::Config::global();
        [FINANCE_SCANNER_URL_KEY, PICKER_URL_KEY]
            .iter()
            .filter_map(|k| cfg.get_param::<String>(k).ok())
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .find(|s| !s.is_empty())
    }
}

/// True when a scanner URL is configured.
pub fn is_configured() -> bool {
    configured_base().is_some()
}

/// The base URL for messages and display; empty when not configured.
pub fn base_url() -> String {
    configured_base().unwrap_or_default()
}

fn require_base() -> Result<String, String> {
    configured_base().ok_or_else(|| NOT_CONFIGURED_MSG.to_string())
}

fn client(timeout: Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|e| e.to_string())
}

/// What the scanner is doing right now. `reachable: false` is a first-class
/// answer, never an error dressed up as empty data.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct PickerStatus {
    pub reachable: bool,
    pub base_url: String,
    /// A scan is in flight — picks will change shortly.
    pub scan_in_progress: bool,
    /// Date of the scan the current results came from, if any.
    pub scan_date: Option<String>,
    /// How many ranked results the last scan produced.
    pub results: Option<u64>,
    /// Why it is unreachable, when it is.
    pub detail: Option<String>,
    /// Something answered on the scanner's address, but it is not the scanner.
    #[serde(default)]
    pub foreign_service: bool,
    /// The HTTP status of an answer that was not a success (a 500, say).
    #[serde(default)]
    pub answered_status: Option<u16>,
}

pub async fn status() -> PickerStatus {
    status_within(PROBE_TIMEOUT).await
}

/// [`status`] with its own time limit.
async fn status_within(timeout: Duration) -> PickerStatus {
    let Some(base) = configured_base() else {
        return PickerStatus {
            detail: Some(NOT_CONFIGURED_MSG.to_string()),
            ..Default::default()
        };
    };
    probe_base(base, timeout).await
}

/// Ask the scanner at `base` for its status.
async fn probe_base(base: String, timeout: Duration) -> PickerStatus {
    let mut out = PickerStatus {
        base_url: base.clone(),
        ..Default::default()
    };
    let Ok(c) = client(timeout) else {
        out.detail = Some("could not build an HTTP client".into());
        return out;
    };
    match c.get(format!("{base}/api/status")).send().await {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(v) = resp.json::<serde_json::Value>().await {
                if looks_like_picker(&v) {
                    out.reachable = true;
                    out.scan_in_progress = v
                        .get("scan_in_progress")
                        .and_then(|b| b.as_bool())
                        .unwrap_or(false);
                    out.scan_date = v
                        .get("scan_date")
                        .or_else(|| v.get("last_scan"))
                        .and_then(|s| s.as_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    out.results = v
                        .get("total_results")
                        .or_else(|| v.get("results"))
                        .and_then(|n| n.as_u64());
                } else {
                    out.foreign_service = true;
                    out.detail = Some(format!(
                        "{base} answered, but it is not the finance scanner. \
                         Another service is using that address; point \
                         `finance_scanner_url` at the scanner."
                    ));
                }
            } else {
                out.foreign_service = true;
                out.detail = Some(format!(
                    "{base} answered, but the body is not scanner JSON — \
                     something else is bound to that address"
                ));
            }
        }
        Ok(resp) => {
            out.answered_status = Some(resp.status().as_u16());
            out.detail = Some(format!("scanner answered {}", resp.status()));
        }
        Err(e) => {
            out.detail = Some(if e.is_connect() || e.is_timeout() {
                "the scanner is not running".to_string()
            } else {
                e.to_string()
            });
        }
    }
    out
}

/// True for the Flask scanner's `/api/status` body. llama-server on the same
/// port speaks a different JSON (`{"status":"ok"}` on `/health`) and must not
/// be treated as a live scanner — that is how a down Picker looked "up".
pub fn looks_like_picker(v: &serde_json::Value) -> bool {
    if v.get("scan_in_progress")
        .and_then(|b| b.as_bool())
        .is_some()
    {
        return true;
    }
    matches!(
        v.get("status").and_then(|s| s.as_str()),
        Some("running" | "idle" | "complete" | "ready")
    )
}

/// Pull a picks array out of a scanner body. Live Picker serves `/api/results`
/// (`results: [...]`); an older revision used `/api/top-picks`. Accept either
/// rather than silently reading zero picks.
pub fn picks_from_body(v: &serde_json::Value) -> Vec<serde_json::Value> {
    v.get("picks")
        .or_else(|| v.get("top_picks"))
        .or_else(|| v.get("results"))
        .and_then(|p| p.as_array())
        .or_else(|| v.as_array())
        .cloned()
        .unwrap_or_default()
}

/// The ranked picks the last scan produced. `Err` means we could not ask;
/// `Ok(empty)` means the scanner answered and had nothing. The caller must not
/// collapse those two.
///
/// Tries `/api/top-picks` then `/api/results` — the live scanner only has the
/// second route.
pub async fn top_picks() -> Result<Vec<serde_json::Value>, String> {
    let base = require_base()?;
    let c = client(CALL_TIMEOUT)?;
    for path in ["/api/top-picks", "/api/results"] {
        let resp = match c.get(format!("{base}{path}")).send().await {
            Ok(r) => r,
            Err(e) => return Err(unreachable_msg(&e)),
        };
        if !resp.status().is_success() {
            if path == "/api/top-picks" {
                continue;
            }
            return Err(format!("scanner answered {}", resp.status()));
        }
        let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
        let picks = picks_from_body(&v);
        if !picks.is_empty() || path == "/api/results" {
            return Ok(picks);
        }
    }
    Ok(Vec::new())
}

/// Tickers the user added on the Finance tab. Overlay on the scanner's own
/// universe — never a replacement. Empty is the usual case.
pub fn extras() -> Vec<String> {
    universe()
}

/// How many names the Picker checkout is ranking, when we can count them.
/// Reads `data/ticker_universe_cache.json` next to the scanner; a miss is
/// `None`, not zero (zero would look like an empty universe).
pub fn checkout_ticker_count() -> Option<(u64, String)> {
    let root = picker_root()?;
    let candidates = [
        root.join("data/ticker_universe_cache.json"),
        root.join("../data/ticker_universe_cache.json"),
    ];
    for path in candidates {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let count = text.matches("\"is_active\": true").count() as u64;
        if count > 0 {
            return Some((count, path.display().to_string()));
        }
    }
    None
}

/// Ask the scanner to run. Returns as soon as the scan is ACCEPTED — a full
/// scan takes many minutes, so waiting for it here would block a tool call
/// past any sensible bound. Poll [`status`] for progress.
///
/// The scanner keeps its own checkout universe. Finance-tab extras are an
/// overlay ranked on the tab, not a replacement list sent here.
pub async fn start_scan() -> Result<String, String> {
    start_scan_with(&[]).await
}

pub async fn start_scan_with(tickers: &[String]) -> Result<String, String> {
    let base = require_base()?;
    let body = if tickers.is_empty() {
        serde_json::json!({})
    } else {
        serde_json::json!({ "tickers": tickers })
    };
    let resp = client(CALL_TIMEOUT)?
        .post(format!("{base}/api/scan"))
        .json(&body)
        .send()
        .await
        .map_err(|e| unreachable_msg(&e))?;
    let status = resp.status();
    let body: serde_json::Value = resp.json().await.unwrap_or_default();
    if !status.is_success() {
        return Err(body
            .get("error")
            .and_then(|e| e.as_str())
            .unwrap_or("the scanner refused the scan")
            .to_string());
    }
    Ok(body
        .get("message")
        .and_then(|m| m.as_str())
        .unwrap_or("scan started")
        .to_string())
}

/// One trade for the user's history. Mirrors the scanner's own required
/// fields — a partial trade is rejected there, so it is rejected here first
/// with a message that says which field is missing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TradeEntry {
    /// ISO date, `YYYY-MM-DD`.
    pub entry_date: String,
    pub ticker: String,
    pub company_name: String,
    pub entry_price: f64,
    pub shares: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_price: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

fn validate_trade(trade: &TradeEntry) -> Result<(), String> {
    if trade.ticker.trim().is_empty() {
        return Err("ticker is required".into());
    }
    if trade.shares <= 0 {
        return Err("shares must be a positive number".into());
    }
    if !(trade.entry_price.is_finite() && trade.entry_price > 0.0) {
        return Err("entry_price must be a positive number".into());
    }
    if !is_iso_date(&trade.entry_date) {
        return Err("entry_date must be an ISO date, YYYY-MM-DD".into());
    }
    if let Some(d) = trade.exit_date.as_deref() {
        if !is_iso_date(d) {
            return Err("exit_date must be an ISO date, YYYY-MM-DD".into());
        }
    }
    if let Some(px) = trade.exit_price {
        if !(px.is_finite() && px > 0.0) {
            return Err("exit_price must be a positive number".into());
        }
    }
    Ok(())
}

fn trade_body(id: Option<&str>, trade: &TradeEntry) -> serde_json::Value {
    let mut v = serde_json::to_value(trade).unwrap_or_else(|_| serde_json::json!({}));
    if let Some(id) = id.filter(|s| !s.is_empty()) {
        if let Some(obj) = v.as_object_mut() {
            obj.insert("id".into(), serde_json::Value::String(id.to_string()));
        }
    }
    v
}

/// Record a trade the user actually made.
///
/// This WRITES to the user's trade history, which is the record their
/// performance is measured against — a wrong entry is not a display bug, it
/// silently poisons every backtest and hit-rate number computed afterwards.
/// So: no defaults invented here, and the caller states every required field.
pub async fn record_trade(trade: &TradeEntry) -> Result<serde_json::Value, String> {
    validate_trade(trade)?;

    let base = require_base()?;
    let resp = client(CALL_TIMEOUT)?
        .post(format!("{base}/api/trades"))
        .json(trade)
        .send()
        .await
        .map_err(|e| unreachable_msg(&e))?;
    let status = resp.status();
    let body: serde_json::Value = resp.json().await.unwrap_or_default();
    if !status.is_success() {
        return Err(body
            .get("error")
            .and_then(|e| e.as_str())
            .unwrap_or("the scanner rejected the trade")
            .to_string());
    }
    Ok(body)
}

/// Correct an already-recorded trade (shares, prices, notes, dates). PUT then
/// PATCH then POST `…/update` — Picker revisions have used all three. Does
/// not place an order.
pub async fn update_trade(id: &str, trade: &TradeEntry) -> Result<serde_json::Value, String> {
    let id = id.trim();
    if id.is_empty() {
        return Err("trade id is required".into());
    }
    validate_trade(trade)?;
    let body = trade_body(Some(id), trade);
    let encoded = urlencoding::encode(id);
    let attempts = [
        ("PUT", format!("/api/trades/{encoded}")),
        ("PATCH", format!("/api/trades/{encoded}")),
        ("POST", format!("/api/trades/{encoded}/update")),
    ];
    let mut last = "scanner has no update-trade route".to_string();
    for (method, path) in attempts {
        match json_call(method, &path, Some(&body)).await {
            Ok(v) => return Ok(v),
            Err(e) if is_missing_route(&e) => {
                last = e;
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    Err(last)
}

/// Close an already-recorded trade in the scanner history. Same honesty as
/// [`record_trade`]: exit date and price come from the user, never inferred.
/// Prefers POST `…/close` and PATCH (partial) before PUT, so a replace-style
/// PUT does not wipe ticker/shares. `existing` is sent on PUT so a full
/// replace still keeps the lot. Does not place an order.
pub async fn close_trade(
    id: &str,
    exit_date: &str,
    exit_price: f64,
    existing: Option<&TradeEntry>,
) -> Result<serde_json::Value, String> {
    let id = id.trim();
    if id.is_empty() {
        return Err("trade id is required".into());
    }
    if !is_iso_date(exit_date) {
        return Err("exit_date must be an ISO date, YYYY-MM-DD".into());
    }
    if !(exit_price.is_finite() && exit_price > 0.0) {
        return Err("exit_price must be a positive number".into());
    }
    let partial = serde_json::json!({
        "id": id,
        "exit_date": exit_date,
        "exit_price": exit_price,
    });
    let encoded = urlencoding::encode(id);
    let close_path = format!("/api/trades/{encoded}/close");
    match json_call("POST", &close_path, Some(&partial)).await {
        Ok(v) => return Ok(v),
        Err(e) if is_missing_route(&e) => {}
        Err(e) => return Err(e),
    }
    match json_call("PATCH", &format!("/api/trades/{encoded}"), Some(&partial)).await {
        Ok(v) => return Ok(v),
        Err(e) if is_missing_route(&e) => {}
        Err(e) => return Err(e),
    }
    let put_body = if let Some(t) = existing {
        let mut full = t.clone();
        full.exit_date = Some(exit_date.to_string());
        full.exit_price = Some(exit_price);
        validate_trade(&full)?;
        trade_body(Some(id), &full)
    } else {
        partial
    };
    json_call("PUT", &format!("/api/trades/{encoded}"), Some(&put_body)).await
}

/// Remove a trade from scanner history. DELETE `/api/trades/<id>`, with a
/// POST-to-delete fallback some Flask revisions used.
pub async fn delete_trade(id: &str) -> Result<(), String> {
    let id = id.trim();
    if id.is_empty() {
        return Err("trade id is required".into());
    }
    let encoded = urlencoding::encode(id);
    let attempts = [
        ("DELETE", format!("/api/trades/{encoded}")),
        ("POST", format!("/api/trades/{encoded}/delete")),
    ];
    let mut last = "scanner has no delete-trade route".to_string();
    for (method, path) in attempts {
        match json_call(method, &path, None).await {
            Ok(_) => return Ok(()),
            Err(e) if is_missing_route(&e) => {
                last = e;
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    Err(last)
}

async fn json_call(
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let base = require_base()?;
    let url = format!("{base}{path}");
    let c = client(CALL_TIMEOUT)?;
    let mut req = match method {
        "PUT" => c.put(&url),
        "PATCH" => c.patch(&url),
        "POST" => c.post(&url),
        "DELETE" => c.delete(&url),
        other => return Err(format!("unsupported method {other}")),
    };
    if let Some(b) = body {
        req = req.json(b);
    }
    let resp = req.send().await.map_err(|e| unreachable_msg(&e))?;
    let status = resp.status();
    let v: serde_json::Value = resp.json().await.unwrap_or_default();
    if status.as_u16() == 404 || status.as_u16() == 405 {
        return Err(format!("scanner answered {status}"));
    }
    if !status.is_success() {
        return Err(v
            .get("error")
            .and_then(|e| e.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| format!("scanner answered {status}")));
    }
    Ok(v)
}

fn is_missing_route(err: &str) -> bool {
    err.contains("404") || err.contains("405") || err.contains("not found")
}

/// One recorded trade, as the Finance tab displays it. Parsed defensively
/// from the scanner's JSON — field names have drifted across revisions.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TradeRow {
    pub id: String,
    pub ticker: String,
    pub company_name: String,
    pub entry_date: String,
    pub entry_price: f64,
    pub shares: i64,
    pub exit_date: Option<String>,
    pub exit_price: Option<f64>,
    pub notes: Option<String>,
}

pub fn parse_trade_row(v: &serde_json::Value) -> Option<TradeRow> {
    let ticker = v
        .get("ticker")
        .or_else(|| v.get("symbol"))
        .and_then(|s| s.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_uppercase();
    let entry_price =
        json_number(v, &["entry_price", "entryPrice", "price"]).filter(|p| *p > 0.0)?;
    // This ledger represents whole shares. A float-to-integer cast alone
    // silently truncates fractional quantities and saturates large values.
    let shares = json_number(v, &["shares", "qty", "quantity"])?;
    if !(1.0..9_007_199_254_740_992.0).contains(&shares) || shares.fract() != 0.0 {
        return None;
    }
    let entry_date = v
        .get("entry_date")
        .or_else(|| v.get("entryDate"))
        .and_then(|s| s.as_str())
        .filter(|s| !s.is_empty());
    Some(TradeRow {
        id: v
            .get("id")
            .map(|id| match id {
                serde_json::Value::Number(n) => n.to_string(),
                serde_json::Value::String(s) => s.clone(),
                _ => String::new(),
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("{ticker}-{}", entry_date.unwrap_or("?"))),
        ticker,
        company_name: v
            .get("company_name")
            .or_else(|| v.get("companyName"))
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_string(),
        entry_date: entry_date.unwrap_or_default().to_string(),
        entry_price,
        shares: shares as i64,
        exit_date: v
            .get("exit_date")
            .or_else(|| v.get("exitDate"))
            .and_then(|s| s.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        exit_price: json_number(v, &["exit_price", "exitPrice"]),
        notes: v
            .get("notes")
            .and_then(|s| s.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    })
}

impl From<&TradeRow> for TradeEntry {
    fn from(t: &TradeRow) -> Self {
        Self {
            entry_date: t.entry_date.clone(),
            ticker: t.ticker.clone(),
            company_name: t.company_name.clone(),
            entry_price: t.entry_price,
            shares: t.shares,
            exit_date: t.exit_date.clone(),
            exit_price: t.exit_price,
            notes: t.notes.clone(),
        }
    }
}

fn json_number(v: &serde_json::Value, keys: &[&str]) -> Option<f64> {
    for k in keys {
        if let Some(n) = v.get(*k) {
            if let Some(f) = n.as_f64().filter(|f| f.is_finite()) {
                return Some(f);
            }
            if let Some(s) = n.as_str() {
                if let Some(f) = parse_money(s) {
                    return Some(f);
                }
            }
        }
    }
    None
}

/// "$12.34", "12.34%", "1,240.00" → f64. None if unreadable.
pub fn parse_money(raw: &str) -> Option<f64> {
    let s = raw
        .trim()
        .trim_start_matches('$')
        .trim_end_matches('%')
        .replace(',', "");
    let s = s.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("n/a") {
        return None;
    }
    s.parse::<f64>().ok().filter(|f| f.is_finite())
}

/// The trades already recorded.
pub async fn trades() -> Result<Vec<serde_json::Value>, String> {
    let base = require_base()?;
    let resp = client(CALL_TIMEOUT)?
        .get(format!("{base}/api/trades"))
        .send()
        .await
        .map_err(|e| unreachable_msg(&e))?;
    if !resp.status().is_success() {
        return Err(format!("scanner answered {}", resp.status()));
    }
    let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    Ok(v.get("trades")
        .and_then(|t| t.as_array())
        .cloned()
        .unwrap_or_default())
}

/// Bring the scanner up through launchd — the mechanism it was already built
/// to run under (`com.picker.stockscanner.plist`, `KeepAlive`), so it survives
/// a restart of this daemon rather than dying with it. Spawning the server as
/// our own child would tie its life to ours, which is exactly wrong for a
/// service the user runs independently.
pub async fn ensure_running() -> Result<String, String> {
    match ensure_running_outcome().await {
        StartOutcome::Running(m) | StartOutcome::Started { message: m, .. } => Ok(m),
        StartOutcome::StillStarting { message: m, .. } | StartOutcome::Failed(m) => Err(m),
    }
}

/// What [`ensure_running_outcome`] found or did.
#[derive(Debug, Clone, PartialEq)]
pub enum StartOutcome {
    /// The scanner answers; nothing was changed.
    Running(String),
    /// launchd was asked to start it. It may not have bound yet.
    Started {
        message: String,
        logs: Option<std::path::PathBuf>,
    },
    /// launchd already has a young scanner process; nothing was changed. It
    /// should bind soon.
    StillStarting {
        message: String,
        logs: Option<std::path::PathBuf>,
    },
    /// It cannot be started, or the address is taken by something else.
    Failed(String),
}

/// One start at a time, process-wide: the close scan, the Finance route and the
/// agent tool can all ask, and a second caller must see the first one's job
/// (as "still starting"), not unload it.
static START_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// [`ensure_running`] with a typed result, for callers that wait for the bind.
pub async fn ensure_running_outcome() -> StartOutcome {
    let _one_at_a_time = START_LOCK.lock().await;
    start_locked().await
}

/// [`ensure_running_outcome`] that gives up waiting for another start after
/// `lock_wait`, with a plain `Failed` instead of queueing behind it forever.
pub async fn ensure_running_outcome_within(lock_wait: Duration) -> StartOutcome {
    match tokio::time::timeout(lock_wait, START_LOCK.lock()).await {
        Ok(_one_at_a_time) => start_locked().await,
        Err(_) => StartOutcome::Failed(format!(
            "another start of the scanner has been running for over {} minutes",
            lock_wait.as_secs() / 60
        )),
    }
}

async fn start_locked() -> StartOutcome {
    match ensure_running_locked().await {
        Ok(o) => o,
        Err(e) => StartOutcome::Failed(e),
    }
}

async fn ensure_running_locked() -> Result<StartOutcome, String> {
    // A test binary never installs a LaunchAgent, runs `launchctl` or `pip`.
    if crate::config::base::real_side_effects_forbidden() {
        return Err("real scanner control is disabled in test builds".into());
    }
    let already = status().await;
    if already.reachable {
        return Ok(StartOutcome::Running(
            "the scanner was already running".into(),
        ));
    }
    if already.foreign_service {
        return Err(already.detail.unwrap_or_else(|| {
            format!(
                "{} is occupied by something that is not the scanner",
                base_url()
            )
        }));
    }
    if !cfg!(target_os = "macos") {
        return Err("starting the scanner is wired for launchd (macOS) only".into());
    }
    let root = picker_root().ok_or_else(|| {
        "the scanner checkout is not configured. Set `picker_root` to its folder, \
         or start the scanner yourself."
            .to_string()
    })?;
    // A scanner that is running but slow to answer must not be restarted blindly:
    // that would kill a scan in progress. Decide before anything is changed, and
    // before the prefetch, whose time would otherwise count as the scanner's age.
    let uid = run("id", &["-u"]).await?;
    let printed = run_owned(
        "launchctl",
        &["print".to_string(), format!("gui/{uid}/{SCANNER_LABEL}")],
    )
    .await
    .ok();
    let mut restarted_hung = false;
    if let JobState::Running(pid) = job_state(printed.as_deref()) {
        let age = run("ps", &["-o", "etime=", "-p", &pid.to_string()])
            .await
            .ok()
            .and_then(|out| parse_etime(&out));
        if age.is_some_and(|a| a < HUNG_AFTER) {
            if let Some(code) = printed.as_deref().and_then(failed_exit_code) {
                let logs = scanner_logs_dir(&root, icloud::may_be_cloud_only(&root));
                return Ok(StartOutcome::StillStarting {
                    message: format!(
                        "The scanner is still starting up; its previous run exited with code \
                         {code}. If it does not come up within three minutes, see \
                         {}/launchd.err.log. Nothing was changed.",
                        logs.display()
                    ),
                    logs: Some(logs),
                });
            }
            let logs = scanner_logs_dir(&root, icloud::may_be_cloud_only(&root));
            return Ok(StartOutcome::StillStarting {
                message: format!(
                    "The scanner is still starting up. Check its status in a few minutes \
                     (up to three); if it stays down, see {}/launchd.err.log. \
                     Nothing was changed.",
                    logs.display()
                ),
                logs: Some(logs),
            });
        }
        // Old, or its age cannot be read. One more, longer look before killing
        // a scanner that may only be busy.
        if status_within(CALL_TIMEOUT).await.reachable {
            return Ok(StartOutcome::Running(format!(
                "scanner is up at {} (it was slow to answer, so it was left running)",
                base_url()
            )));
        }
        restarted_hung = true;
    }
    // Files stored only in iCloud fail to read for the scanner's Python. Bring
    // them down first, a few at a time. This runs before any check of the
    // checkout's own files: a folder that is still iCloud-only may not even
    // answer `is_file()`. If time runs out, start anyway (the job is allowed
    // to download) and say so.
    let still_downloading = prefetch_checkout(&root).await?;
    let script = root.join("csv_web_server.py");
    if !script.is_file() {
        return Err(format!(
            "Picker checkout at {} has no csv_web_server.py — nothing to start",
            root.display()
        ));
    }
    let python = ensure_python_with_flask(&root).await?;

    let home = dirs::home_dir().ok_or("no home directory")?;
    let agents = home.join("Library/LaunchAgents");
    tokio::fs::create_dir_all(&agents)
        .await
        .map_err(|e| e.to_string())?;
    let plist_dst = agents.join("com.picker.stockscanner.plist");
    let plist_src = root.join("com.picker.stockscanner.plist");
    // Logs stay out of a cloud-synced checkout: a log file that iCloud evicts
    // or locks would stop the scanner from starting.
    let logs = scanner_logs_dir(&root, icloud::may_be_cloud_only(&root));
    tokio::fs::create_dir_all(&logs)
        .await
        .map_err(|e| e.to_string())?;
    // A checkout may ship a plist; it points at the checkout's own `.venv`, so
    // it is rewritten to the Python chosen above (keeping its other keys). With
    // none, write one that points at the Flask entrypoint so launchd can Keep
    // the process across daemon restarts — the original reason this is not a
    // child of permagentd.
    let shipped = if plist_src.is_file() {
        read_shipped_plist(&plist_src).await
    } else {
        None
    };
    let body = match shipped.and_then(|v| adjust_shipped_plist(v, &python, &root, &logs)) {
        Some(value) => render_plist(&value),
        None => launch_plist_body(&python, &script, &root, &logs),
    };
    // Prove the new definition before anything is unloaded: write it beside the
    // real one, lint it, then rename it into place.
    let plist_new = agents.join("com.picker.stockscanner.plist.new");
    tokio::fs::write(&plist_new, body)
        .await
        .map_err(|e| format!("could not write the launch agent: {e}"))?;
    if let Err(e) = run("plutil", &["-lint", &plist_new.to_string_lossy()]).await {
        let _ = tokio::fs::remove_file(&plist_new).await;
        return Err(plain_failure(
            "The scanner's new launch agent is not valid, so the existing one was left alone",
            &e,
        ));
    }
    tokio::fs::rename(&plist_new, &plist_dst)
        .await
        .map_err(|e| format!("could not install the launch agent: {e}"))?;

    let cmds = launchctl_commands(&uid, &plist_dst);
    // A job loaded from an older plist keeps that definition: `bootstrap` fails
    // on it and `kickstart` would start the old one. Unload first so the plist
    // just written is the one that runs. Not loaded is fine, so this may fail.
    // The checks and the download above took time; a scanner that came up in
    // the meantime must not be unloaded.
    if status().await.reachable {
        return Ok(StartOutcome::Running(format!(
            "scanner is up at {} (it came up while the launch agent was being prepared, \
             so it was left running)",
            base_url()
        )));
    }
    let _ = run_owned("launchctl", &cmds.bootout).await;
    let mut boot = run_owned("launchctl", &cmds.bootstrap).await;
    for _ in 0..3 {
        if boot.is_ok() {
            break;
        }
        // bootout can still be settling; give launchd a moment and retry.
        tokio::time::sleep(Duration::from_millis(500)).await;
        boot = run_owned("launchctl", &cmds.bootstrap).await;
    }
    boot.map_err(|e| {
        format!(
            "The scanner's launch agent is not loaded: any older one was unloaded to replace \
             it and the new one failed to load ({}). Load it with `launchctl bootstrap gui/{uid} \
             {}`.",
            plain_failure("launchctl said", &e),
            plist_dst.display()
        )
    })?;
    // Not `-k`: after `bootout` the job is fresh, and a kill would stop the
    // process `RunAtLoad` just started. Without RunAtLoad this starts it.
    run_owned("launchctl", &cmds.kickstart)
        .await
        .map_err(|e| plain_failure("Could not start the scanner", &e))?;

    // Bind is not instant. Wait long enough that a successful start is
    // visible on the next poll, and a failed start returns the real reason.
    for _ in 0..8 {
        tokio::time::sleep(Duration::from_millis(400)).await;
        if status().await.reachable {
            return Ok(StartOutcome::Running(format!(
                "scanner is up at {} (launchd {}){}{}",
                base_url(),
                plist_dst.display(),
                if restarted_hung {
                    HUNG_RESTART_NOTE
                } else {
                    ""
                },
                still_downloading.as_deref().unwrap_or("")
            )));
        }
    }
    Ok(StartOutcome::Started {
        message: format!(
            "asked launchd to start the scanner ({}). It takes a few seconds to bind {}. \
             If it stays down, Flask may have failed — see {}/launchd.err.log{}{}",
            plist_dst.display(),
            base_url(),
            logs.display(),
            if restarted_hung {
                HUNG_RESTART_NOTE
            } else {
                ""
            },
            still_downloading.as_deref().unwrap_or("")
        ),
        logs: Some(logs),
    })
}

/// How long the picker waits for iCloud-only checkout files before telling the
/// model they are still downloading.
const PREFETCH_BUDGET: Duration = Duration::from_secs(90);
/// Files downloaded at the same time.
const PREFETCH_CONCURRENCY: usize = 4;

/// Download the checkout's iCloud-only files (see `CHECKOUT_SKIP_DIRS`) with a
/// time limit. `Ok(Some(note))` when time ran out: the plain "N of M ready"
/// sentence, for the model, appended to the start result. Never a traceback.
async fn prefetch_checkout(root: &std::path::Path) -> Result<Option<String>, String> {
    if !icloud::may_be_cloud_only(root) {
        return Ok(None);
    }
    let root = root.to_path_buf();
    tokio::task::spawn_blocking(move || {
        match icloud::prefetch_tree(
            &root,
            icloud::CHECKOUT_SKIP_DIRS,
            PREFETCH_CONCURRENCY,
            PREFETCH_BUDGET,
        ) {
            Ok(()) => None,
            Err(p) => Some(partial_download_note(p.ready, p.total)),
        }
    })
    .await
    .map_err(|e| format!("checking the scanner's files failed: {e}"))
}

/// What the model is told when the scanner was started with some checkout
/// files still downloading: the agreed sentence, then what happens next.
fn partial_download_note(ready: usize, total: usize) -> String {
    format!(
        " Note: Some of the scanner's files are still downloading from iCloud ({ready} of \
         {total} ready). It was started anyway and downloads the rest as it needs them; check \
         its status in a minute rather than starting it again."
    )
}

const SCANNER_LABEL: &str = "com.picker.stockscanner";

/// A running scanner that does not answer is left alone while younger than this.
/// Longer than the close scan's three-minute wait for a scanner to bind, so a
/// manual Start during that wait cannot unload the scanner still starting.
const HUNG_AFTER: Duration = Duration::from_secs(200);

const HUNG_RESTART_NOTE: &str = " Note: a scanner that had stopped answering was restarted.";

/// What `launchctl print` says about the scanner's job.
#[derive(Debug, PartialEq, Eq)]
enum JobState {
    NotLoaded,
    LoadedNotRunning,
    Running(u32),
}

/// Pure: the code of the job's last exit from `launchctl print` output, when it
/// was a failure (anything but 0 or "(never exited)"). It can be stale, so it is
/// only reported as a fact about the previous run.
fn failed_exit_code(printed: &str) -> Option<String> {
    printed.lines().find_map(|line| {
        let v = line.trim().strip_prefix("last exit code = ")?.trim();
        let code = v.split(|c: char| !c.is_ascii_digit()).next()?;
        (!code.is_empty() && code != "0").then(|| code.to_string())
    })
}

/// Pure: the age from `ps -o etime=` output, `[[dd-]hh:]mm:ss`. `None` for
/// anything else.
fn parse_etime(raw: &str) -> Option<Duration> {
    let s = raw.trim();
    let (days, rest) = match s.split_once('-') {
        Some((d, rest)) => (d.parse::<u64>().ok()?, rest),
        None => (0, s),
    };
    let parts: Vec<u64> = rest
        .split(':')
        .map(|p| p.parse::<u64>().ok())
        .collect::<Option<_>>()?;
    let secs = match parts.as_slice() {
        [m, s] => m.checked_mul(60)?.checked_add(*s)?,
        [h, m, s] => h
            .checked_mul(3600)?
            .checked_add(m.checked_mul(60)?)?
            .checked_add(*s)?,
        _ => return None,
    };
    Some(Duration::from_secs(
        days.checked_mul(86_400)?.checked_add(secs)?,
    ))
}

/// Pure: the job's state from `launchctl print` output. `None` means the
/// command failed, which is what it does for a job that is not loaded.
fn job_state(printed: Option<&str>) -> JobState {
    let Some(text) = printed else {
        return JobState::NotLoaded;
    };
    let pid = text.lines().find_map(|line| {
        line.trim()
            .strip_prefix("pid = ")
            .filter(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|rest| rest.parse::<u32>().ok())
    });
    match pid {
        Some(pid) => JobState::Running(pid),
        None => JobState::LoadedNotRunning,
    }
}

/// Where the scanner's logs go: next to the checkout normally, in Permagent's
/// own data folder when the checkout is in a cloud-synced folder.
fn scanner_logs_dir(root: &std::path::Path, cloud_synced: bool) -> std::path::PathBuf {
    if cloud_synced {
        crate::config::paths::Paths::in_data_dir("picker-logs")
    } else {
        root.join("logs")
    }
}

/// Where Permagent keeps the scanner's virtual environment when the checkout is
/// cloud-synced: under `data_dir/python-envs`, one folder per checkout path.
fn managed_venv_dir(root: &std::path::Path, data_dir: &std::path::Path) -> std::path::PathBuf {
    // FNV-1a: stable across runs and builds, unlike `DefaultHasher`.
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in root.to_string_lossy().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    data_dir
        .join("python-envs")
        .join(format!("picker-{hash:016x}"))
}

/// The launchctl arguments, in the order they run.
struct LaunchctlCommands {
    bootout: Vec<String>,
    bootstrap: Vec<String>,
    kickstart: Vec<String>,
}

fn launchctl_commands(uid: &str, plist: &std::path::Path) -> LaunchctlCommands {
    let domain = format!("gui/{uid}");
    let service = format!("{domain}/com.picker.stockscanner");
    LaunchctlCommands {
        bootout: vec!["bootout".into(), service.clone()],
        bootstrap: vec![
            "bootstrap".into(),
            domain,
            plist.to_string_lossy().into_owned(),
        ],
        kickstart: vec!["kickstart".into(), service],
    }
}

/// One or two plain sentences for the model from a failed step's raw error.
/// A Python traceback ends with its cause, so that last line is kept; any other
/// output keeps its first line (launchctl's last line suggests `sudo`). An
/// iCloud read failure is named as that, not as a lock.
fn plain_failure(what: &str, raw: &str) -> String {
    if raw.contains(icloud::DEADLOCK_PHRASE) || raw.contains("[Errno 11]") {
        return format!(
            "{what}: a file it needs is stored only in iCloud and has not finished downloading. \
             Nothing is locked or broken; try again in a minute."
        );
    }
    let mut lines = raw.lines().map(str::trim).filter(|l| !l.is_empty());
    let line = if raw.contains("Traceback (most recent call last)") {
        lines.next_back()
    } else {
        lines.next()
    }
    .unwrap_or("no details were given");
    let line: String = line.chars().take(240).collect();
    format!("{what}: {line}")
}

/// The shipped plist as a JSON value, via `plutil` (handles XML and binary
/// plists). `None` when it cannot be read or holds types JSON cannot carry.
async fn read_shipped_plist(path: &std::path::Path) -> Option<serde_json::Value> {
    let text = run(
        "plutil",
        &["-convert", "json", "-o", "-", &path.to_string_lossy()],
    )
    .await
    .ok()?;
    serde_json::from_str(&text).ok()
}

/// Point a shipped plist at the chosen Python, move its logs, and ask launchd to
/// download iCloud-only files for the job; every other key is kept. `None` when
/// its first program argument is not a Python interpreter, so the caller writes
/// a fresh plist instead.
fn adjust_shipped_plist(
    mut plist: serde_json::Value,
    python: &std::path::Path,
    workdir: &std::path::Path,
    logs: &std::path::Path,
) -> Option<serde_json::Value> {
    use serde_json::Value;
    let dict = plist.as_object_mut()?;
    {
        let first = dict
            .get_mut("ProgramArguments")?
            .as_array_mut()?
            .first_mut()?;
        let is_python = std::path::Path::new(first.as_str()?)
            .file_name()?
            .to_string_lossy()
            .to_ascii_lowercase()
            .starts_with("python");
        if !is_python {
            return None;
        }
        *first = Value::String(python.to_string_lossy().into_owned());
    }
    // `Program`, when present, wins over `ProgramArguments[0]` and would keep
    // running the old Python.
    dict.remove("Program");
    dict.insert("Label".into(), "com.picker.stockscanner".into());
    dict.insert("MaterializeDatalessFiles".into(), Value::Bool(true));
    dict.insert(
        "StandardOutPath".into(),
        logs.join("launchd.out.log").to_string_lossy().into(),
    );
    dict.insert(
        "StandardErrorPath".into(),
        logs.join("launchd.err.log").to_string_lossy().into(),
    );
    dict.entry("WorkingDirectory")
        .or_insert_with(|| workdir.to_string_lossy().into());
    Some(plist)
}

/// A property list as XML. Handles what JSON can carry: dict, array, string,
/// bool and numbers.
fn render_plist(value: &serde_json::Value) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n",
    );
    write_plist_value(value, 0, &mut out);
    out.push_str("</plist>\n");
    out
}

fn write_plist_value(value: &serde_json::Value, depth: usize, out: &mut String) {
    use serde_json::Value;
    let pad = "  ".repeat(depth);
    match value {
        Value::Object(map) => {
            out.push_str(&format!("{pad}<dict>\n"));
            for (key, inner) in map {
                out.push_str(&format!("{pad}  <key>{}</key>\n", xml_escape(key)));
                write_plist_value(inner, depth + 1, out);
            }
            out.push_str(&format!("{pad}</dict>\n"));
        }
        Value::Array(items) => {
            out.push_str(&format!("{pad}<array>\n"));
            for item in items {
                write_plist_value(item, depth + 1, out);
            }
            out.push_str(&format!("{pad}</array>\n"));
        }
        Value::String(text) => {
            out.push_str(&format!("{pad}<string>{}</string>\n", xml_escape(text)))
        }
        Value::Bool(true) => out.push_str(&format!("{pad}<true/>\n")),
        Value::Bool(false) => out.push_str(&format!("{pad}<false/>\n")),
        Value::Number(n) if n.is_f64() => out.push_str(&format!("{pad}<real>{n}</real>\n")),
        Value::Number(n) => out.push_str(&format!("{pad}<integer>{n}</integer>\n")),
        // A property list has no null; the key is simply absent.
        Value::Null => {}
    }
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// A fresh plist for the scanner: the chosen Python on the Flask entrypoint,
/// iCloud downloads allowed for the job, logs in `logs`.
fn launch_plist_body(
    python: &std::path::Path,
    script: &std::path::Path,
    workdir: &std::path::Path,
    logs: &std::path::Path,
) -> String {
    render_plist(&serde_json::json!({
        "Label": "com.picker.stockscanner",
        "ProgramArguments": [python.to_string_lossy(), script.to_string_lossy()],
        "WorkingDirectory": workdir.to_string_lossy(),
        "RunAtLoad": true,
        "KeepAlive": false,
        "MaterializeDatalessFiles": true,
        "StandardOutPath": logs.join("launchd.out.log").to_string_lossy(),
        "StandardErrorPath": logs.join("launchd.err.log").to_string_lossy(),
    }))
}

/// Packages the scanner process actually imports. The checkout's
/// `requirements.txt` also lists `sqlite3` (stdlib) and `ta-lib` (needs a
/// C library) — those are not needed to bind the Flask server.
const PICKER_RUNTIME_PACKAGES: &[&str] = &[
    "flask",
    "jinja2",
    "loguru",
    "pandas",
    "numpy",
    "yfinance",
    "requests",
    "beautifulsoup4",
    "lxml",
    "pydantic",
    "python-dotenv",
];

/// The Python the scanner runs under. In a cloud-synced checkout the virtual
/// environment lives in Permagent's data folder, never in the checkout, and the
/// owner's existing `.venv` is only used (never changed) when all its files are
/// on this Mac and it imports Flask.
async fn ensure_python_with_flask(root: &std::path::Path) -> Result<std::path::PathBuf, String> {
    let synced = icloud::may_be_cloud_only(root);
    let managed = synced.then(|| managed_venv_dir(root, &crate::config::paths::Paths::data_dir()));
    if let Some(venv) = &managed {
        let py = venv.join("bin/python");
        if py.is_file() && python_imports_flask(&py).await {
            return Ok(py);
        }
    }
    for rel in [
        ".venv/bin/python",
        ".venv/bin/python3",
        "venv/bin/python",
        "venv/bin/python3",
    ] {
        let py = root.join(rel);
        if !py.is_file() {
            continue;
        }
        if synced && venv_has_cloud_only_files(&py).await {
            continue;
        }
        if python_imports_flask(&py).await {
            return Ok(py);
        }
    }
    if let Ok(py) = which_python().await {
        if python_imports_flask(&py).await {
            return Ok(py);
        }
    }
    let venv = managed.unwrap_or_else(|| root.join(".venv"));
    if let Some(parent) = venv.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    let what = "Setting up the scanner's Python environment failed";
    tokio::time::timeout(PYTHON_SETUP_TIMEOUT, async {
        crate::python_runtime::ensure_venv(&venv).await?;
        crate::python_runtime::pip_install(&venv, PICKER_RUNTIME_PACKAGES).await
    })
    .await
    .map_err(|_| {
        format!(
            "{what}: it did not finish within {} minutes",
            PYTHON_SETUP_TIMEOUT.as_secs() / 60
        )
    })?
    .map_err(|e| plain_failure(what, &e))?;
    let py = venv.join("bin/python");
    if python_imports_flask(&py).await {
        Ok(py)
    } else {
        Err(format!(
            "Installed the scanner's packages into {} but Flask still does not import.",
            venv.display()
        ))
    }
}

/// Whether the virtual environment holding `python` (`<venv>/bin/python`) has
/// any file stored only in iCloud. Checks the folder, never reads a file.
async fn venv_has_cloud_only_files(python: &std::path::Path) -> bool {
    let Some(venv) = python.parent().and_then(|bin| bin.parent()) else {
        return true;
    };
    let venv = venv.to_path_buf();
    tokio::task::spawn_blocking(move || !icloud::find_dataless(&venv, &[], 1).is_empty())
        .await
        // If the check itself could not run, do not trust the environment.
        .unwrap_or(true)
}

async fn which_python() -> Result<std::path::PathBuf, String> {
    let out = run("which", &["python3"]).await?;
    let p = std::path::PathBuf::from(out);
    if p.is_file() {
        Ok(p)
    } else {
        Err("python3 not on PATH".into())
    }
}

async fn python_imports_flask(python: &std::path::Path) -> bool {
    // Bounded: a Python started from an iCloud folder may be waiting on a download.
    let mut command = tokio::process::Command::new(python);
    command
        .args(["-B", "-c", "import flask"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(Duration::from_secs(30), command.status()).await {
        Ok(Ok(status)) => status.success(),
        _ => false,
    }
}

async fn run_owned(bin: &str, args: &[String]) -> Result<String, String> {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run(bin, &refs).await
}

/// No launchctl, plutil, ps or id call has any reason to take this long; one
/// that hangs would otherwise hold the single start lock for good.
const RUN_TIMEOUT: Duration = Duration::from_secs(60);
/// Creating the virtual environment and installing Flask and friends.
const PYTHON_SETUP_TIMEOUT: Duration = Duration::from_secs(10 * 60);

async fn run(bin: &str, args: &[&str]) -> Result<String, String> {
    let out = tokio::time::timeout(
        RUN_TIMEOUT,
        tokio::process::Command::new(bin)
            .args(args)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| {
        format!(
            "{bin} did not finish within {} seconds",
            RUN_TIMEOUT.as_secs()
        )
    })?
    .map_err(|e| format!("{bin} could not run: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{bin} {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn unreachable_msg(e: &reqwest::Error) -> String {
    if e.is_connect() || e.is_timeout() {
        format!(
            "the scanner is not running at {} — start it first",
            base_url()
        )
    } else {
        e.to_string()
    }
}

/// Require a zero-padded calendar date before recording or closing a trade.
fn is_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| matches!(i, 4 | 7) || c.is_ascii_digit())
        && s.parse::<chrono::NaiveDate>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_non_scanner_answer_is_marked_foreign() {
        use wiremock::matchers::path;
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(path("/api/status"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "model": "llama"
            })))
            .mount(&server)
            .await;
        let st = probe_base(server.uri(), Duration::from_secs(5)).await;
        assert!(!st.reachable);
        assert!(st.foreign_service);
        assert_eq!(st.answered_status, None);
        assert!(st.detail.unwrap().contains("not the finance scanner"));
    }

    #[tokio::test]
    async fn a_non_json_answer_is_marked_foreign() {
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>hi</html>"))
            .mount(&server)
            .await;
        let st = probe_base(server.uri(), Duration::from_secs(5)).await;
        assert!(st.foreign_service && !st.reachable);
    }

    #[tokio::test]
    async fn an_error_answer_records_its_status_and_is_not_foreign() {
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        let st = probe_base(server.uri(), Duration::from_secs(5)).await;
        assert!(!st.reachable && !st.foreign_service);
        assert_eq!(st.answered_status, Some(503));
    }

    #[tokio::test]
    async fn a_real_scanner_answer_is_reachable() {
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "scan_in_progress": false
            })))
            .mount(&server)
            .await;
        let st = probe_base(server.uri(), Duration::from_secs(5)).await;
        assert!(st.reachable && !st.foreign_service);
        assert_eq!(st.answered_status, None);
    }

    #[tokio::test]
    async fn a_start_waiting_on_a_stuck_start_gives_up_with_a_plain_failure() {
        let _held = START_LOCK.lock().await;
        let out = ensure_running_outcome_within(Duration::from_millis(50)).await;
        match out {
            StartOutcome::Failed(m) => {
                assert!(m.contains("another start of the scanner"), "{m}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_closed_port_is_neither_foreign_nor_an_answer() {
        let st = probe_base("http://127.0.0.1:9".into(), Duration::from_secs(5)).await;
        assert!(!st.reachable && !st.foreign_service);
        assert_eq!(st.answered_status, None);
    }

    #[test]
    fn iso_dates_only() {
        assert!(is_iso_date("2026-08-07"));
        assert!(is_iso_date("2024-02-29"));
        assert!(!is_iso_date("2026-02-29"));
        assert!(!is_iso_date("2026-04-31"));
        assert!(!is_iso_date("08/07/2026"));
        assert!(!is_iso_date("yesterday"));
        assert!(!is_iso_date(""));
        assert!(!is_iso_date("2026-8-7"));
        assert!(!is_iso_date("2026-08-07T00:00:00Z"));
    }

    #[test]
    fn universe_parses_mixed_separators_and_dedupes() {
        let got = parse_universe("aapl, SHOP.TO\nbrk.b; $msft  aapl");
        assert_eq!(got, vec!["AAPL", "SHOP.TO", "BRK.B", "MSFT"]);
    }

    #[test]
    fn universe_drops_non_tickers() {
        assert!(parse_universe("!!! 123").is_empty());
        assert_eq!(parse_universe("OK"), vec!["OK"]);
        assert!(parse_universe("123").is_empty());
    }

    fn valid_trade() -> TradeEntry {
        TradeEntry {
            entry_date: "2026-08-07".into(),
            ticker: "ENB".into(),
            company_name: "Enbridge".into(),
            entry_price: 42.5,
            shares: 100,
            exit_date: None,
            exit_price: None,
            notes: None,
        }
    }

    /// Validation runs BEFORE any request, so a malformed trade fails with a
    /// message naming the field rather than as a connection error — and it
    /// fails the same way whether or not the scanner happens to be up.
    #[tokio::test]
    async fn a_malformed_trade_is_rejected_by_field_not_by_the_network() {
        let cases: Vec<(TradeEntry, &str)> = vec![
            (
                TradeEntry {
                    ticker: "  ".into(),
                    ..valid_trade()
                },
                "ticker",
            ),
            (
                TradeEntry {
                    shares: 0,
                    ..valid_trade()
                },
                "shares",
            ),
            (
                TradeEntry {
                    entry_price: 0.0,
                    ..valid_trade()
                },
                "entry_price",
            ),
            (
                TradeEntry {
                    entry_price: f64::NAN,
                    ..valid_trade()
                },
                "entry_price",
            ),
            (
                TradeEntry {
                    entry_date: "yesterday".into(),
                    ..valid_trade()
                },
                "entry_date",
            ),
            (
                TradeEntry {
                    exit_date: Some("soon".into()),
                    ..valid_trade()
                },
                "exit_date",
            ),
        ];
        for (trade, field) in cases {
            let err = record_trade(&trade).await.expect_err("must be rejected");
            assert!(
                err.contains(field),
                "error should name the offending field, got: {err}"
            );
        }
    }

    #[tokio::test]
    async fn a_malformed_close_is_rejected_by_field_not_by_the_network() {
        let err = close_trade("42", "soon", 10.0, None)
            .await
            .expect_err("bad exit_date");
        assert!(err.contains("exit_date"), "got {err}");
        let err = close_trade("42", "2026-08-21", 0.0, None)
            .await
            .expect_err("bad exit_price");
        assert!(err.contains("exit_price"), "got {err}");
        let err = close_trade("  ", "2026-08-21", 10.0, None)
            .await
            .expect_err("empty id");
        assert!(err.contains("id"), "got {err}");
    }

    #[tokio::test]
    async fn a_malformed_update_is_rejected_by_field_not_by_the_network() {
        let err = update_trade("  ", &valid_trade())
            .await
            .expect_err("empty id");
        assert!(err.contains("id"), "got {err}");
        let err = update_trade(
            "42",
            &TradeEntry {
                ticker: "  ".into(),
                ..valid_trade()
            },
        )
        .await
        .expect_err("empty ticker");
        assert!(err.contains("ticker"), "got {err}");
    }

    #[tokio::test]
    async fn delete_trade_refuses_an_empty_id() {
        let err = delete_trade("").await.expect_err("empty id");
        assert!(err.contains("id"), "got {err}");
    }

    #[test]
    fn llama_server_health_is_not_the_scanner() {
        assert!(!looks_like_picker(&serde_json::json!({"status": "ok"})));
        assert!(looks_like_picker(
            &serde_json::json!({"scan_in_progress": false, "last_scan": ""})
        ));
        assert!(looks_like_picker(&serde_json::json!({"status": "idle"})));
    }

    #[test]
    fn generated_plist_points_at_the_flask_entrypoint() {
        let body = launch_plist_body(
            std::path::Path::new("/opt/homebrew/bin/python3"),
            std::path::Path::new("/tmp/Picker/pre_surge_scanner/csv_web_server.py"),
            std::path::Path::new("/tmp/Picker/pre_surge_scanner"),
            std::path::Path::new("/tmp/Picker/pre_surge_scanner/logs"),
        );
        assert!(body.contains("com.picker.stockscanner"));
        assert!(body.contains("csv_web_server.py"));
        assert!(body.contains("/opt/homebrew/bin/python3"));
        assert!(body.contains("WorkingDirectory"));
    }

    #[test]
    fn generated_plist_lets_launchd_download_icloud_files_and_logs_elsewhere() {
        let body = launch_plist_body(
            std::path::Path::new("/data/python-envs/picker-1/bin/python"),
            std::path::Path::new("/Users/t/Documents/dev/picker/csv_web_server.py"),
            std::path::Path::new("/Users/t/Documents/dev/picker"),
            std::path::Path::new("/data/picker-logs"),
        );
        assert!(body.contains("<key>MaterializeDatalessFiles</key>\n  <true/>"));
        assert!(body.contains("/data/python-envs/picker-1/bin/python"));
        assert!(body.contains("/data/picker-logs/launchd.err.log"));
        assert!(!body.contains("/Documents/dev/picker/logs"));
        assert!(body.contains("<key>KeepAlive</key>\n  <false/>"));
    }

    fn shipped_plist() -> serde_json::Value {
        serde_json::json!({
            "Label": "com.picker.stockscanner",
            "ProgramArguments": [
                "/Users/t/Documents/dev/picker/.venv/bin/python",
                "/Users/t/Documents/dev/picker/csv_web_server.py"
            ],
            "WorkingDirectory": "/Users/t/Documents/dev/picker",
            "KeepAlive": true,
            "ThrottleInterval": 30,
            "EnvironmentVariables": {"FLASK_ENV": "production"},
            "StandardOutPath": "/Users/t/Documents/dev/picker/logs/out.log",
            "StandardErrorPath": "/Users/t/Documents/dev/picker/logs/err.log"
        })
    }

    #[test]
    fn a_shipped_plist_is_repointed_and_keeps_its_other_keys() {
        let adjusted = adjust_shipped_plist(
            shipped_plist(),
            std::path::Path::new("/data/python-envs/picker-1/bin/python"),
            std::path::Path::new("/Users/t/Documents/dev/picker"),
            std::path::Path::new("/data/picker-logs"),
        )
        .expect("python plist is adjusted");
        assert_eq!(
            adjusted["ProgramArguments"][0],
            "/data/python-envs/picker-1/bin/python"
        );
        assert_eq!(
            adjusted["ProgramArguments"][1],
            "/Users/t/Documents/dev/picker/csv_web_server.py"
        );
        assert_eq!(adjusted["MaterializeDatalessFiles"], true);
        assert_eq!(adjusted["KeepAlive"], true);
        assert_eq!(adjusted["ThrottleInterval"], 30);
        assert_eq!(adjusted["EnvironmentVariables"]["FLASK_ENV"], "production");
        assert_eq!(
            adjusted["WorkingDirectory"],
            "/Users/t/Documents/dev/picker"
        );
        assert_eq!(
            adjusted["StandardOutPath"],
            "/data/picker-logs/launchd.out.log"
        );
        assert_eq!(
            adjusted["StandardErrorPath"],
            "/data/picker-logs/launchd.err.log"
        );
    }

    #[test]
    fn a_shipped_plist_that_does_not_run_python_is_replaced_not_edited() {
        let mut plist = shipped_plist();
        plist["ProgramArguments"][0] = "/bin/sh".into();
        assert!(adjust_shipped_plist(
            plist,
            std::path::Path::new("/p/bin/python"),
            std::path::Path::new("/w"),
            std::path::Path::new("/l"),
        )
        .is_none());
        assert!(adjust_shipped_plist(
            serde_json::json!({"Label": "x"}),
            std::path::Path::new("/p/bin/python"),
            std::path::Path::new("/w"),
            std::path::Path::new("/l"),
        )
        .is_none());
    }

    #[test]
    fn rendered_plists_are_escaped_xml_with_typed_values() {
        let xml = render_plist(&serde_json::json!({
            "A": "x & <y>",
            "B": [1, 2.5, true, false],
            "C": {"D": "e"}
        }));
        assert!(xml.starts_with("<?xml"));
        assert!(xml.contains("<string>x &amp; &lt;y&gt;</string>"));
        assert!(xml.contains("<integer>1</integer>"));
        assert!(xml.contains("<real>2.5</real>"));
        assert!(xml.contains("<true/>"));
        assert!(xml.contains("<false/>"));
        assert!(xml.contains("<key>D</key>"));
        assert!(xml.trim_end().ends_with("</plist>"));
    }

    #[test]
    fn launchctl_unloads_the_old_job_before_loading_and_starting_the_new_one() {
        let c = launchctl_commands(
            "501",
            std::path::Path::new("/L/com.picker.stockscanner.plist"),
        );
        assert_eq!(c.bootout, ["bootout", "gui/501/com.picker.stockscanner"]);
        assert_eq!(
            c.bootstrap,
            ["bootstrap", "gui/501", "/L/com.picker.stockscanner.plist"]
        );
        assert_eq!(
            c.kickstart,
            ["kickstart", "gui/501/com.picker.stockscanner"]
        );
    }

    #[test]
    fn the_managed_venv_is_outside_the_checkout_and_stable_per_checkout() {
        let data = std::path::Path::new("/data");
        let a = managed_venv_dir(std::path::Path::new("/Users/t/Documents/dev/picker"), data);
        let b = managed_venv_dir(std::path::Path::new("/Users/t/Documents/dev/picker"), data);
        let c = managed_venv_dir(std::path::Path::new("/Users/t/Documents/dev/other"), data);
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(a.starts_with("/data/python-envs"));
        assert!(!a.starts_with("/Users/t/Documents"));
    }

    #[test]
    fn logs_leave_a_cloud_synced_checkout_only() {
        let root = std::path::Path::new("/Users/t/Documents/dev/picker");
        assert_eq!(
            scanner_logs_dir(std::path::Path::new("/Users/t/Developer/picker"), false),
            std::path::Path::new("/Users/t/Developer/picker/logs")
        );
        assert!(!scanner_logs_dir(root, true).starts_with(root));
    }

    #[test]
    fn failures_reach_the_model_as_one_plain_line_not_a_traceback() {
        let trace = "Traceback (most recent call last):\n  File \"x.py\", line 1\n\
                     ModuleNotFoundError: No module named 'flask'\n";
        let msg = plain_failure("Could not start the scanner", trace);
        assert_eq!(
            msg,
            "Could not start the scanner: ModuleNotFoundError: No module named 'flask'"
        );
        assert!(!msg.contains("Traceback"));
        assert!(!msg.contains('\n'));
    }

    #[test]
    fn a_launchctl_failure_keeps_its_first_line_not_the_sudo_advice() {
        let raw = "Bootstrap failed: 5: Input/output error\nTry re-running the command as root for richer errors.\n";
        let msg = plain_failure("Could not load", raw);
        assert_eq!(
            msg,
            "Could not load: Bootstrap failed: 5: Input/output error"
        );
        assert!(!msg.contains("root"));
    }

    #[test]
    fn errno_110_and_111_are_not_mistaken_for_icloud() {
        let msg = plain_failure("x", "OSError: [Errno 111] Connection refused");
        assert!(!msg.contains("iCloud"), "{msg}");
    }

    #[test]
    fn a_shipped_programs_key_is_removed_so_the_new_python_runs() {
        let mut plist = shipped_plist();
        plist["Program"] = "/old/.venv/bin/python".into();
        let adjusted = adjust_shipped_plist(
            plist,
            std::path::Path::new("/p/bin/python"),
            std::path::Path::new("/w"),
            std::path::Path::new("/l"),
        )
        .unwrap();
        assert!(adjusted.get("Program").is_none());
    }

    #[test]
    fn launchctl_print_output_is_read_as_running_idle_or_not_loaded() {
        let running = "gui/501/com.picker.stockscanner = {\n\tstate = running\n\tpid = 4242\n\tlast exit code = (never exited)\n}";
        let idle =
            "gui/501/com.picker.stockscanner = {\n\tstate = not running\n\tlast exit code = 1\n}";
        assert_eq!(job_state(Some(running)), JobState::Running(4242));
        assert_eq!(job_state(Some(idle)), JobState::LoadedNotRunning);
        assert_eq!(job_state(None), JobState::NotLoaded);
        // A key that merely ends in "pid" is not a process id.
        assert_eq!(
            job_state(Some("\tspawn pid = abc\n\tppid = 1\n")),
            JobState::LoadedNotRunning
        );
    }

    #[test]
    fn a_failed_last_exit_is_reported_as_a_fact_about_the_previous_run() {
        assert_eq!(
            failed_exit_code("\tlast exit code = 1\n").as_deref(),
            Some("1")
        );
        assert_eq!(
            failed_exit_code("\tlast exit code = 78: EX_CONFIG\n").as_deref(),
            Some("78")
        );
        assert_eq!(
            failed_exit_code("\tlast exit code = (never exited)\n"),
            None
        );
        assert_eq!(failed_exit_code("\tlast exit code = 0\n"), None);
        assert_eq!(failed_exit_code("\tstate = running\n"), None);
    }

    #[test]
    fn huge_ages_do_not_overflow() {
        assert_eq!(parse_etime("99999999999999999999-01:02:03"), None);
        assert!(parse_etime("18446744073709551615-01:02:03").is_none());
    }

    #[test]
    fn process_age_is_read_from_ps_etime() {
        assert_eq!(parse_etime("05:07"), Some(Duration::from_secs(307)));
        assert_eq!(parse_etime("  01:02:03\n"), Some(Duration::from_secs(3723)));
        assert_eq!(
            parse_etime("2-03:04:05"),
            Some(Duration::from_secs(2 * 86_400 + 3 * 3600 + 4 * 60 + 5))
        );
        for bad in ["", "abc", "1:2:3:4", "5", "x-01:02", "01:xx"] {
            assert_eq!(parse_etime(bad), None, "{bad}");
        }
        assert!(parse_etime("03:19").unwrap() < HUNG_AFTER);
        assert!(parse_etime("03:20").unwrap() >= HUNG_AFTER);
    }

    #[test]
    fn a_partial_download_note_keeps_the_agreed_sentence_and_says_it_started() {
        let note = partial_download_note(3, 9);
        assert!(note.contains("(3 of 9 ready). It was started anyway"));
        assert!(note.contains("rather than starting it again"));
    }

    #[test]
    fn an_icloud_failure_is_named_as_icloud_and_not_as_a_lock() {
        for raw in [
            "OSError: [Errno 11] Resource deadlock avoided",
            "cat: .venv/pyvenv.cfg: Resource deadlock avoided",
        ] {
            let msg = plain_failure("Could not start the scanner", raw);
            assert!(msg.contains("stored only in iCloud"), "{msg}");
            assert!(msg.contains("Nothing is locked"), "{msg}");
        }
    }

    #[test]
    fn a_very_long_failure_line_is_shortened() {
        let msg = plain_failure("x", &"a".repeat(1000));
        assert!(msg.chars().count() < 260);
    }

    #[test]
    fn the_downloading_message_has_the_agreed_wording() {
        assert_eq!(
            icloud::checkout_downloading_message(40, 120),
            "The scanner's files are still downloading from iCloud (40 of 120 ready). \
             Try again in a minute."
        );
    }

    #[test]
    fn the_not_configured_message_names_the_real_key_and_no_dev_history() {
        assert!(NOT_CONFIGURED_MSG.contains("`finance_scanner_url`"));
        assert!(NOT_CONFIGURED_MSG.contains("not configured"));
        assert!(!NOT_CONFIGURED_MSG.contains("8080"));
    }

    #[test]
    fn picks_from_body_reads_live_results_shape() {
        let v = serde_json::json!({
            "results": [
                {"ticker": "ENB", "rsi": "52.1", "total_score": 18, "rank": 1}
            ]
        });
        let picks = picks_from_body(&v);
        assert_eq!(picks.len(), 1);
        assert_eq!(picks[0]["ticker"], "ENB");
    }

    #[test]
    fn picks_from_body_reads_legacy_top_picks_shape() {
        let v = serde_json::json!({"picks": [{"ticker": "AAPL"}]});
        assert_eq!(picks_from_body(&v).len(), 1);
        let bare = serde_json::json!([{"ticker": "MSFT"}]);
        assert_eq!(picks_from_body(&bare).len(), 1);
    }

    #[test]
    fn parse_money_strips_currency_and_commas() {
        assert_eq!(parse_money("$1,240.00"), Some(1240.0));
        assert_eq!(parse_money("N/A"), None);
        assert_eq!(parse_money("52.1%"), Some(52.1));
        for invalid in ["NaN", "inf", "-inf", "1e500"] {
            assert_eq!(parse_money(invalid), None);
        }
    }

    #[test]
    fn trade_rows_retain_legacy_dates_and_never_round_quantities() {
        let mut row = serde_json::json!({
            "symbol":"abc", "entryDate":"2026-12-10", "entryPrice":"$5.20", "qty":"1,200.0"
        });
        let parsed = parse_trade_row(&row).unwrap();
        assert_eq!(parsed.id, "ABC-2026-12-10");
        assert_eq!(parsed.shares, 1200);
        for qty in ["3.7", "-4", "0", "inf", "9007199254740993", "1e25"] {
            row["qty"] = qty.into();
            assert!(parse_trade_row(&row).is_none(), "{qty}");
        }
        row["qty"] = 5.into();
        for price in ["NaN", "0", "-1", "1e500"] {
            row["entryPrice"] = price.into();
            assert!(parse_trade_row(&row).is_none(), "{price}");
        }
    }

    #[test]
    fn parse_trade_row_reads_picker_shape() {
        let v = serde_json::json!({
            "id": 7,
            "ticker": "enb",
            "company_name": "Enbridge",
            "entry_date": "2026-01-15",
            "entry_price": 52.1,
            "shares": 100
        });
        let t = parse_trade_row(&v).unwrap();
        assert_eq!(t.ticker, "ENB");
        assert_eq!(t.id, "7");
        assert!(t.exit_date.is_none());
    }
}
