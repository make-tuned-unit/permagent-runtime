use crate::agents::extension::PlatformExtensionContext;
use crate::agents::mcp_client::{Error, McpClientTrait};
use crate::agents::tool_execution::ToolCallContext;
use async_trait::async_trait;
use rmcp::model::{
    CallToolResult, Content, Implementation, InitializeResult, JsonObject, ListToolsResult,
    ServerCapabilities, Tool, ToolAnnotations,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::Mutex;
use tokio_util::sync::CancellationToken;

pub static EXTENSION_NAME: &str = "browser";

/// Port the hosting daemon is bound to. The daemon exports it at startup;
/// when unset (tests, embedded use) we fall back to the default daemon port.
pub const CONTROL_PLANE_PORT_ENV: &str = "PERMAGENT_CONTROL_PLANE_PORT";
const DEFAULT_CONTROL_PLANE_PORT: u16 = 3001;

fn parse_control_plane_port(raw: Option<&str>) -> u16 {
    raw.and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|p| *p != 0)
        .unwrap_or(DEFAULT_CONTROL_PLANE_PORT)
}

pub fn control_plane_port() -> u16 {
    parse_control_plane_port(std::env::var(CONTROL_PLANE_PORT_ENV).ok().as_deref())
}

pub fn control_plane_url(path: &str) -> String {
    format!("http://127.0.0.1:{}{}", control_plane_port(), path)
}

/// The daemon's own bearer token, read from the file the server loads it from
/// at startup. The browser and desktop bridges require it: a proxied request
/// (`tailscale serve`, a tunnel) also arrives from loopback, so the peer
/// address alone proves nothing. This tool runs in-process in the daemon, so
/// reading it is same-trust. Same shape as `pronunciation::daemon_token`.
async fn bridge_token() -> Option<String> {
    let path = crate::config::paths::Paths::data_dir()
        .join("secrets")
        .join("daemon_token.json");
    let content = tokio::fs::read_to_string(path).await.ok()?;
    let parsed: serde_json::Value = serde_json::from_str(&content).ok()?;
    Some(parsed.get("token")?.as_str()?.to_string())
}

/// What a bridge call says when the daemon token cannot be read: a broken
/// install, not "the desktop browser is not connected".
const NO_DAEMON_TOKEN: &str = "Permagent's daemon token (secrets/daemon_token.json) could not be \
     read, so the browser bridge cannot be called. Restart Permagent; if this persists, the \
     install needs repair.";

/// `builder` carrying the daemon token, or [`NO_DAEMON_TOKEN`] without one: the
/// bridge would refuse the call anyway, with a status the tool reads as
/// "desktop not connected".
fn with_bridge_token(
    builder: reqwest::RequestBuilder,
    token: Option<String>,
) -> Result<reqwest::RequestBuilder, String> {
    token
        .map(|token| builder.bearer_auth(token))
        .ok_or_else(|| NO_DAEMON_TOKEN.to_string())
}

/// A POST to one of the daemon's same-box bridges, carrying the daemon token.
async fn bridge_post(
    client: &reqwest::Client,
    path: &str,
) -> Result<reqwest::RequestBuilder, String> {
    // F1: present the per-start bridge credential when this process can find
    // one (the daemon holds it in memory; a CLI session reads it from
    // secrets/bridge_token). The daemon accepts either it or the master token,
    // so a readable bridge credential is enough and the master token stays off
    // the wire. Only without one does the master token go out.
    let builder = client.post(control_plane_url(path));
    let credential = crate::security::bridge_credential::for_client().filter(|c| !c.is_empty());
    // Skip reading the master token at all when the bridge credential suffices.
    let master = if credential.is_some() {
        None
    } else {
        bridge_token().await
    };
    authenticate_bridge_request(builder, credential, master)
}

/// Pure choice of credential for a bridge POST: the bridge token alone when
/// there is one; the master bearer only when there is none; the named error
/// when there is neither.
fn authenticate_bridge_request(
    builder: reqwest::RequestBuilder,
    bridge_credential: Option<String>,
    master_token: Option<String>,
) -> Result<reqwest::RequestBuilder, String> {
    match bridge_credential {
        Some(credential) => {
            Ok(builder.header(crate::security::bridge_credential::HEADER, credential))
        }
        None => with_bridge_token(builder, master_token),
    }
}
const READ_BYTE_CAP: usize = 2 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;

#[derive(Debug, Serialize, Deserialize)]
struct PageContent {
    title: String,
    url: String,
    content: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    truncated: bool,
    #[serde(default)]
    webview_id: Option<String>,
    #[serde(default)]
    navigation_generation: Option<u64>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct BrowserReadExpectation {
    webview_id: String,
    navigation_generation: u64,
    url: String,
}

fn browser_page_content_result(
    page: PageContent,
    expected: Option<&BrowserReadExpectation>,
) -> Result<Vec<Content>, String> {
    match page.status.as_str() {
        "no_tab" => return Err("No browser tab is currently active in Permagent.".to_string()),
        "error" => return Err(format!("Could not read the browser page: {}", page.content)),
        "ok" | "non_html_document" => {}
        other => return Err(format!("Browser returned an unknown page status: {other}")),
    }
    if let Some(expected) =
        expected.filter(|_| matches!(page.status.as_str(), "ok" | "non_html_document"))
    {
        let expected_url = reqwest::Url::parse(&expected.url)
            .map_err(|_| "The last browser navigation URL is invalid.".to_string())?;
        let actual = reqwest::Url::parse(&page.url)
            .map_err(|_| "The browser returned an invalid page URL.".to_string())?;
        if actual != expected_url
            || page.webview_id.as_deref() != Some(expected.webview_id.as_str())
            || page.navigation_generation != Some(expected.navigation_generation)
        {
            return Err("The active browser page does not match the loaded navigation opened by this session. The page may have changed or another tab may be active.".to_string());
        }
    }
    let mut text = format!(
        "Page: {}\nURL: {}\n\n{}",
        page.title, page.url, page.content
    );
    if page.truncated {
        text.push_str("\n\nNote: This page was long and the content above is truncated.");
    }
    Ok(vec![Content::text(text)])
}

// ── Act-on-page (#649 / #622): a11y-ref snapshot + click/type/select ─────────
// These mirror the daemon's `browser_act.rs` shapes; the tool POSTs to the same
// loopback bridge the read path uses and formats the JSON for the model.

#[derive(Debug, Serialize, Deserialize)]
struct SnapshotOption {
    #[serde(default)]
    label: String,
    #[serde(default)]
    value: String,
    #[serde(default)]
    label_truncated: bool,
    #[serde(default)]
    value_truncated: bool,
    #[serde(default)]
    disabled: bool,
    #[serde(default)]
    selected: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct SnapshotElement {
    #[serde(rename = "ref")]
    ref_id: u32,
    role: String,
    name: String,
    #[serde(default)]
    tag: String,
    #[serde(default)]
    value: Option<String>,
    #[serde(default)]
    options: Vec<SnapshotOption>,
    #[serde(default)]
    options_truncated: bool,
    /// Consequence class the page script gave this control (`desktop_purchase`,
    /// `desktop_send`, ...), absent when it is not consequential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    consequence: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PageSnapshot {
    #[serde(default)]
    url: String,
    #[serde(default)]
    webview_id: Option<String>,
    #[serde(default)]
    elements: Vec<SnapshotElement>,
    #[serde(default)]
    truncated: bool,
    #[serde(default)]
    status: String,
    /// Generation these refs were stamped in — bound to the session and
    /// presented back on act, so another session's snapshot of the same shared
    /// webview invalidates them instead of silently re-pointing them (#939).
    #[serde(default)]
    generation: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct ActResult {
    ok: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    snapshot: Option<PageSnapshot>,
    /// What the app saw after a click: "changed", "unchanged", "changing" or
    /// "unknown"; absent for the other actions and from an older app.
    #[serde(default)]
    observed: Option<String>,
}

/// Client-side mirror of the daemon's `validate_act`: fail-closed on the action
/// set so the model gets a clear error without a round-trip.
fn validate_act_args(action: &str, value: Option<&str>) -> Result<(), String> {
    match action {
        "click" => Ok(()),
        "type" => value
            .map(|_| ())
            .ok_or_else(|| "The 'type' action needs a `value` (the text to type).".to_string()),
        "select" => match value {
            Some(v) if !v.is_empty() => Ok(()),
            _ => Err(
                "The 'select' action needs a non-empty `value` (the option to choose).".to_string(),
            ),
        },
        other => Err(format!(
            "Unknown action '{other}'. Use 'click', 'type', or 'select'."
        )),
    }
}

fn parse_browser_ref(value: Option<&serde_json::Value>) -> Option<u32> {
    let value = value?;
    if let Some(number) = value.as_u64() {
        return u32::try_from(number).ok();
    }
    // Observed tool calls can carry integer refs as decimal strings despite
    // the MCP integer schema. Accept only an unsigned ASCII
    // integer representation; keep signs, fractions, whitespace and overflow
    // fail-closed so a ref can never be truncated or reinterpreted.
    let text = value.as_str()?;
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse::<u32>().ok()
}

/// Render a snapshot as a compact, groundable list the model can read and act on.
fn format_snapshot(snap: &PageSnapshot) -> String {
    match snap.status.as_str() {
        "no_tab" => {
            return "No browser tab is currently open in Permagent. The user needs a page open \
                    in the browser for this to work."
                .to_string()
        }
        "refused_scheme" => {
            return "This isn't a web page (file:// or a custom scheme), so it can't be acted on. \
                    Only http(s) pages are supported."
                .to_string()
        }
        "error" => {
            return "The page could not be read for interactive elements (blank or still loading)."
                .to_string()
        }
        _ => {}
    }
    if snap.elements.is_empty() {
        return format!("No interactive elements were found on {}.", snap.url);
    }
    let mut out = format!(
        "Page: {}\nInteractive elements ({}):\n",
        snap.url,
        snap.elements.len()
    );
    for el in &snap.elements {
        out.push_str(&format!(
            "[{}] {} {}",
            el.ref_id,
            el.role,
            serde_json::to_string(&el.name).unwrap_or_else(|_| "\"\"".to_string())
        ));
        if let Some(v) = &el.value {
            if !v.is_empty() {
                out.push_str(&format!(
                    " = {}",
                    serde_json::to_string(v).unwrap_or_else(|_| "\"\"".to_string())
                ));
            }
        }
        out.push('\n');
        for option in &el.options {
            out.push_str("    option label=");
            out.push_str(
                &serde_json::to_string(&option.label).unwrap_or_else(|_| "\"\"".to_string()),
            );
            out.push_str(" value=");
            out.push_str(
                &serde_json::to_string(&option.value).unwrap_or_else(|_| "\"\"".to_string()),
            );
            if option.disabled {
                out.push_str(" [disabled]");
            }
            if option.selected {
                out.push_str(" [selected]");
            }
            if option.label_truncated || option.value_truncated {
                out.push_str(" [text truncated]");
            }
            out.push('\n');
        }
        if el.options_truncated {
            out.push_str("    (more options omitted by snapshot limit)\n");
        }
    }
    if snap.truncated {
        out.push_str(
            "\n(Only the first elements are shown — the page has more than the snapshot cap.)\n",
        );
    }
    out.push_str(
        "\nCall act_on_page once, then wait for its new refs. \
         Use click to toggle a checkbox. Verify all fields before submitting once.",
    );
    out
}

pub struct BrowserClient {
    info: InitializeResult,
    snapshot_bindings: Mutex<HashMap<String, SnapshotBinding>>,
    requested_pages: Mutex<HashMap<String, BrowserReadExpectation>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PageIdentity {
    webview_id: String,
    page_url: String,
    /// The snapshot generation this session's refs belong to (#939).
    generation: String,
}

#[derive(Default)]
struct SnapshotBinding {
    request_generation: u64,
    identity: Option<PageIdentity>,
}

fn begin_snapshot_request(
    bindings: &mut HashMap<String, SnapshotBinding>,
    session_id: &str,
) -> u64 {
    let binding = bindings.entry(session_id.to_string()).or_default();
    binding.request_generation = binding.request_generation.wrapping_add(1);
    binding.identity = None;
    binding.request_generation
}

fn complete_snapshot_request(
    bindings: &mut HashMap<String, SnapshotBinding>,
    session_id: &str,
    request_generation: u64,
    identity: Option<PageIdentity>,
) -> bool {
    let Some(binding) = bindings.get_mut(session_id) else {
        return false;
    };
    if binding.request_generation != request_generation {
        return false;
    }
    binding.identity = identity;
    true
}

fn consume_snapshot_identity(
    bindings: &mut HashMap<String, SnapshotBinding>,
    session_id: &str,
) -> Option<(u64, PageIdentity)> {
    let binding = bindings.entry(session_id.to_string()).or_default();
    binding.request_generation = binding.request_generation.wrapping_add(1);
    binding
        .identity
        .take()
        .map(|identity| (binding.request_generation, identity))
}

fn page_identity_from_snapshot(snapshot: &PageSnapshot) -> Option<PageIdentity> {
    let webview_id = snapshot.webview_id.as_ref().filter(|id| !id.is_empty())?;
    if snapshot.status != "ok"
        || snapshot.generation.is_empty()
        || !is_allowed_browser_page_url(&snapshot.url)
    {
        return None;
    }
    Some(PageIdentity {
        webview_id: webview_id.clone(),
        page_url: snapshot.url.clone(),
        generation: snapshot.generation.clone(),
    })
}

fn act_snapshot_identity(result: &ActResult) -> Option<PageIdentity> {
    result
        .snapshot
        .as_ref()
        .and_then(page_identity_from_snapshot)
}

/// What can be said of an action that ran. A click says what was seen on the
/// page, never "done": a model that takes an unchanged page for a failure
/// clicks again, and that has sent a form twice.
fn act_outcome(action: &str, ref_id: u32, observed: Option<&str>) -> String {
    if action != "click" {
        return format!("Done: {action} on ref {ref_id}.");
    }
    match observed {
        Some("changed") => format!(
            "Clicked ref {ref_id}. The page changed after the click. That alone does not prove \
             that it worked: check the page before you report success."
        ),
        Some("unchanged") => format!(
            "Clicked ref {ref_id}, but nothing on the page was seen to change. This is neither a \
             failure nor a success: it could not be confirmed, and the click may have gone \
             through out of sight (on the server, in another tab). Read the page with \
             read_browser_content or get_page_snapshot before you repeat the click or report \
             success."
        ),
        Some("changing") => format!(
            "Clicked ref {ref_id}. The page may still be changing or loading. Look again with \
             get_page_snapshot before the next step, and do not repeat the click."
        ),
        _ => format!(
            "Clicked ref {ref_id}. The app did not say whether the page changed. Read the page \
             before you repeat the click or report success."
        ),
    }
}

/// An action that was sent and whose end nobody saw. Never worded as a failure,
/// for the same reason as in [`act_outcome`].
fn act_outcome_unknown(action: &str, ref_id: u32, why: &str) -> String {
    format!(
        "It is not known whether the {action} on ref {ref_id} went through: {why} Look at the \
         page with get_page_snapshot or read_browser_content before you repeat it or report \
         success."
    )
}

fn format_act_success(
    action: &str,
    ref_id: u32,
    observed: Option<&str>,
    snapshot: Option<&PageSnapshot>,
    snapshot_binding_current: bool,
) -> String {
    let mut out = act_outcome(action, ref_id, observed);
    if !snapshot_binding_current {
        out.push_str(" A newer browser request replaced its snapshot. Call get_page_snapshot before acting again.");
    } else if let Some(snap) = snapshot {
        out.push_str("\n\n");
        out.push_str(&format_snapshot(snap));
    } else {
        out.push_str(" The browser did not return a fresh snapshot; inspect the page before using another ref.");
    }
    out
}

fn format_act_failure(
    error: &str,
    snapshot: Option<&PageSnapshot>,
    snapshot_binding_current: bool,
) -> String {
    let mut out = error.to_string();
    if !snapshot_binding_current {
        out.push_str(" A newer browser request replaced this result; call get_page_snapshot before acting again.");
    } else if let Some(snap) = snapshot {
        out.push_str("\n\nFresh browser snapshot after the rejected action:\n");
        out.push_str(&format_snapshot(snap));
    } else {
        out.push_str(" The browser did not return a fresh snapshot; call get_page_snapshot before acting again.");
    }
    out
}

fn is_allowed_browser_page_url(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

/// The daemon's refusals of a request that no browser panel can answer. It sends
/// them before anything reaches a page. A panel comes up when the app opens a
/// page, which is what `open_website` asks for.
fn no_browser_panel(status: reqwest::StatusCode) -> Option<&'static str> {
    match status {
        reqwest::StatusCode::SERVICE_UNAVAILABLE => Some(
            "The Permagent app is not open on this Mac, so there is no browser to use. Open it \
             with wake_desktop_app, wait a few seconds and try again. read_webpage reads a public \
             page without the app.",
        ),
        reqwest::StatusCode::CONFLICT => Some(
            "The Permagent app is open, but its browser is not, so there is no page to read or \
             act on. Open the page with open_website: that brings the browser up.",
        ),
        _ => None,
    }
}

fn bridge_http_error(operation: &str, status: reqwest::StatusCode) -> String {
    if let Some(reason) = no_browser_panel(status) {
        return reason.to_string();
    }
    if status == reqwest::StatusCode::GATEWAY_TIMEOUT {
        return format!("Timed out waiting for the browser UI to {operation}.");
    }
    format!("Browser {operation} failed with status {status}.")
}

/// Refusal/error text for `open_website`. Unlike reads and actions, opening a
/// page only needs the Mac app (it brings the browser panel up itself).
fn open_website_http_error(url: &str, status: reqwest::StatusCode) -> String {
    match status {
        reqwest::StatusCode::SERVICE_UNAVAILABLE => format!(
            "The Permagent app is not open on this Mac, so there is no browser to open {url} in. \
             Open it with wake_desktop_app, wait a few seconds and try again. read_webpage reads \
             a public page without the app."
        ),
        reqwest::StatusCode::GATEWAY_TIMEOUT => {
            "Timed out waiting for the Permagent browser to create and select the requested tab."
                .to_string()
        }
        reqwest::StatusCode::BAD_GATEWAY => {
            "The Permagent browser could not create or select the requested tab.".to_string()
        }
        other => format!("Browser navigate rejected: {other}"),
    }
}

fn page_snapshot_error(snapshot: &PageSnapshot) -> Option<String> {
    match snapshot.status.as_str() {
        "ok" => None,
        "no_tab" => Some("No browser tab is currently active in Permagent.".to_string()),
        "refused_scheme" => Some(
            "This isn't a web page (file:// or a custom scheme), so it can't be acted on. Only http(s) pages are supported."
                .to_string(),
        ),
        "error" => Some("The browser page could not be read for interactive elements.".to_string()),
        other => Some(format!("Browser returned an unknown snapshot status: {other}")),
    }
}

fn act_result_error(result: &ActResult, action: &str, ref_id: u32) -> Option<String> {
    if result.ok {
        return None;
    }
    if result.observed.as_deref() == Some("unknown") {
        let why = result
            .error
            .as_deref()
            .unwrap_or("the page did not answer.");
        return Some(act_outcome_unknown(action, ref_id, why));
    }
    let reason = result.error.as_deref().unwrap_or("unknown error");
    Some(format!("Couldn't {action} on ref {ref_id}: {reason}"))
}

/// Accept bare domains ("bbc.com") by assuming https; refuse non-web schemes.
fn normalize_web_url(input: &str) -> Result<String, String> {
    let url = input.trim();
    if url.is_empty() {
        return Err("No URL given".to_string());
    }
    if url.starts_with("https://") || url.starts_with("http://") {
        return Ok(url.to_string());
    }
    if url.contains("://") {
        return Err(format!("Only http(s) URLs are supported, got: {url}"));
    }
    Ok(format!("https://{url}"))
}

/// Parse a URL the way the fetch client will (WHATWG: `\` counts as `/`,
/// decimal and octal IPv4 forms are normalised), and refuse what must never be
/// fetched or shown as a destination: a backslash, credentials in the URL, a
/// scheme other than http(s), or no host. ONE parser serves the SSRF guard and
/// the voice confirm card, so the host a card names is the host that is fetched.
pub(crate) fn checked_url(input: &str) -> Result<reqwest::Url, String> {
    let input = input.trim();
    if input.contains('\\') {
        return Err("A backslash in a URL is not allowed".to_string());
    }
    let url = reqwest::Url::parse(input).map_err(|e| format!("Invalid URL: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!(
            "Only http(s) URLs are supported, got: {}",
            url.scheme()
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("A URL with a user name or password in it is not allowed".to_string());
    }
    if url.host().is_none() {
        return Err("URL has no host".to_string());
    }
    Ok(url)
}

/// The host a [`checked_url`] really points at, lowercased, without a trailing
/// dot and without IPv6 brackets. `None` when the URL is refused.
pub(crate) fn display_host(input: &str) -> Option<String> {
    let url = checked_url(input).ok()?;
    Some(match url.host()? {
        url::Host::Domain(d) => d.trim_end_matches('.').to_ascii_lowercase(),
        url::Host::Ipv4(ip) => ip.to_string(),
        url::Host::Ipv6(ip) => ip.to_string(),
    })
}

/// Lowercased host from a URL (strips scheme, userinfo, port, IPv6 brackets).
/// Uses the WHATWG parser when the URL parses, so it names the host that would
/// really be contacted; the string split is only the fallback for inputs that
/// are not full URLs.
fn host_of(url: &str) -> String {
    if let Ok(parsed) = reqwest::Url::parse(url.trim()) {
        match parsed.host() {
            Some(url::Host::Domain(d)) => return d.to_ascii_lowercase(),
            Some(url::Host::Ipv4(ip)) => return ip.to_string(),
            Some(url::Host::Ipv6(ip)) => return ip.to_string(),
            None => {}
        }
    }
    url.split("://")
        .nth(1)
        .and_then(|rest| rest.split(['/', '?', '#']).next())
        .map(|authority| authority.rsplit('@').next().unwrap_or(authority))
        .map(|hostport| {
            // Strip :port — careful with IPv6 brackets.
            if let Some(stripped) = hostport.strip_prefix('[') {
                stripped.split(']').next().unwrap_or(stripped).to_string()
            } else {
                hostport.split(':').next().unwrap_or(hostport).to_string()
            }
        })
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// `64:ff9b::/96`: the well-known NAT64 prefix. Its last 32 bits are an IPv4
/// address that a gateway connects to, so it is private exactly when that IPv4
/// address is (as with `::ffff:a.b.c.d`). Public IPv4 hosts stay reachable on
/// an IPv6-only network.
fn nat64_embedded(v6: &std::net::Ipv6Addr) -> Option<std::net::Ipv4Addr> {
    let s = v6.segments();
    (s[0] == 0x64 && s[1] == 0xff9b && s[2..6].iter().all(|x| *x == 0)).then(|| {
        std::net::Ipv4Addr::new(
            (s[6] >> 8) as u8,
            (s[6] & 0xff) as u8,
            (s[7] >> 8) as u8,
            (s[7] & 0xff) as u8,
        )
    })
}

/// `::/96` (IPv4-compatible, deprecated): the first 96 bits zero and a non-zero
/// IPv4 address after them. `::` and `::1` are handled as unspecified/loopback.
fn is_v4_compatible(v6: &std::net::Ipv6Addr) -> bool {
    let s = v6.segments();
    s[..6].iter().all(|x| *x == 0) && (s[6] != 0 || s[7] > 1)
}

/// True for any address the hub must never connect to: loopback, RFC1918
/// private, link-local (incl. the 169.254.169.254 cloud-metadata endpoint),
/// CGNAT, unspecified/broadcast, and their IPv6 equivalents (ULA fc00::/7,
/// link-local fe80::/10, IPv4-mapped).
fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || o[0] == 0
                || (o[0] == 100 && (64..=127).contains(&o[1])) // 100.64.0.0/10 CGNAT
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || (v6.segments()[0] & 0xfe00) == 0xfc00 // fc00::/7 unique-local
                || (v6.segments()[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
                || (v6.segments()[0] & 0xffc0) == 0xfec0 // fec0::/10 site-local (deprecated)
                || nat64_embedded(&v6).is_some_and(|m| is_private_ip(IpAddr::V4(m))) // 64:ff9b::/96 gateway to that IPv4
                || is_v4_compatible(&v6) // ::/96 with a non-zero embedded IPv4
                || v6
                    .to_ipv4_mapped()
                    .is_some_and(|m| is_private_ip(IpAddr::V4(m)))
        }
    }
}

/// SSRF guard for the SERVER-SIDE FETCH path (`read_webpage`, `listen`) — where
/// the DAEMON itself fetches the URL. Unlike a naive string check, this RESOLVES
/// a DNS name and checks the resolved IP(s), so a public name that resolves to
/// 127.0.0.1 / 169.254.169.254 / a LAN address is refused (DNS-rebinding /
/// metadata SSRF). Blocking (DNS): the initial check runs via spawn_blocking; the
/// redirect hook runs it on reqwest's connection thread.
///
/// This is NOT the guard for opening a URL in the in-app webview. That path is
/// the user viewing their OWN browser (including a `localhost` dev server), not a
/// server-side fetch, so it uses `guard_webview_url` instead — which ALLOWS
/// loopback/private hosts but still blocks non-http(s) schemes. Keeping the two
/// apart is deliberate: loosening this one would re-open the SSRF hole.
///
pub(crate) fn guard_fetch_host(url: &str) -> Result<(), String> {
    resolve_fetch_host(url).map(|_| ())
}

/// Resolve and validate a fetch target, returning the exact addresses reqwest
/// must use. Callers pin these into their client to close DNS-rebinding TOCTOU.
fn resolve_fetch_host(url: &str) -> Result<(String, Vec<SocketAddr>), String> {
    let parsed = checked_url(url)?;
    let host = display_host(url).unwrap_or_default();
    if host.is_empty() {
        return Err("URL has no host".to_string());
    }
    // Names that must never be treated as public, even if they resolve.
    if host == "localhost" || host.ends_with(".local") || host.ends_with(".localhost") {
        return Err(format!(
            "Refusing to fetch a private/loopback host ({host})"
        ));
    }
    // An IP literal is checked directly — no DNS.
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| "URL has no usable port".to_string())?;
    if let Ok(ip) = host.parse::<IpAddr>() {
        return if is_private_ip(ip) {
            Err(format!(
                "Refusing to fetch a private/loopback address ({host})"
            ))
        } else {
            Ok((host, vec![SocketAddr::new(ip, port)]))
        };
    }
    // A DNS name: resolve and check EVERY address it points at.
    let addrs = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|e| format!("Could not resolve host {host}: {e}"))?;
    let mut validated = Vec::new();
    for sa in addrs {
        if is_private_ip(sa.ip()) {
            return Err(format!(
                "Refusing to fetch {host} — it resolves to a private/loopback address"
            ));
        }
        validated.push(sa);
    }
    if validated.is_empty() {
        return Err(format!("Host {host} did not resolve to any address"));
    }
    Ok((pin_key(&parsed), validated))
}

/// The name reqwest looks a pin up by: the host EXACTLY as the URL spells it,
/// trailing dot included. Pinning under any other spelling misses, and the name
/// is resolved again at connect time (DNS rebinding).
fn pin_key(url: &reqwest::Url) -> String {
    url.host_str().unwrap_or_default().to_string()
}

/// GET a public URL server-side with the full guard on EVERY hop: the one URL
/// parser, the private-address check after DNS resolution, the resolved
/// addresses pinned into the client, no proxy (a configured proxy would bypass
/// the pin), and redirects followed by hand so each hop is checked again. A
/// bearer token is sent only to the host of the first URL. Returns the final
/// response and its URL.
pub(crate) async fn guarded_get(
    start: &str,
    user_agent: &str,
    timeout: std::time::Duration,
    bearer: Option<&str>,
) -> Result<(reqwest::Response, String), String> {
    let mut url = start.to_string();
    let first_origin = origin_of(start);
    // ONE deadline for the whole chain, hops included.
    let deadline = std::time::Instant::now() + timeout;
    let mut redirects = 0;
    loop {
        let remaining = deadline
            .checked_duration_since(std::time::Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| "The request took too long".to_string())?;
        let guard_url = url.clone();
        // The DNS lookup is inside the deadline too.
        let (key, addrs) = tokio::time::timeout(
            remaining,
            tokio::task::spawn_blocking(move || resolve_fetch_host(&guard_url)),
        )
        .await
        .map_err(|_| "The request took too long".to_string())?
        .map_err(|e| format!("SSRF guard task panicked: {e}"))??;
        let remaining = deadline
            .checked_duration_since(std::time::Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| "The request took too long".to_string())?;
        let client = reqwest::Client::builder()
            .user_agent(user_agent)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .resolve_to_addrs(&key, &addrs)
            .timeout(remaining)
            .build()
            .map_err(|e| format!("HTTP client error: {e}"))?;
        let mut req = client.get(&url);
        if let Some(token) = bearer {
            if bearer_allowed(&first_origin, &origin_of(&url)) {
                req = req.header("Authorization", format!("Bearer {token}"));
            }
        }
        let response = req
            .send()
            .await
            .map_err(|e| format!("Could not fetch {url}: {e}"))?;
        if !response.status().is_redirection() {
            return Ok((response, url));
        }
        if redirects >= MAX_REDIRECTS {
            return Err("Too many redirects".to_string());
        }
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .ok_or_else(|| format!("{url} redirected without a Location header"))?
            .to_str()
            .map_err(|e| format!("{url} returned an invalid redirect Location: {e}"))?;
        url = reqwest::Url::parse(&url)
            .and_then(|base| base.join(location))
            .map_err(|e| format!("{url} returned an invalid redirect Location: {e}"))?
            .to_string();
        redirects += 1;
    }
}

/// scheme, host and port of a URL: what must ALL match before a credential is
/// sent to a redirect hop.
fn origin_of(url: &str) -> Option<(String, String, u16)> {
    let u = reqwest::Url::parse(url).ok()?;
    Some((
        u.scheme().to_string(),
        u.host_str()?.to_ascii_lowercase(),
        u.port_or_known_default()?,
    ))
}

fn bearer_allowed(
    first: &Option<(String, String, u16)>,
    hop: &Option<(String, String, u16)>,
) -> bool {
    matches!((first, hop), (Some(a), Some(b)) if a == b)
}

/// Read a response body, at most `cap` bytes, streaming. The rest is dropped.
pub(crate) async fn read_capped(
    mut resp: reqwest::Response,
    cap: usize,
) -> Result<Vec<u8>, String> {
    let mut body = Vec::with_capacity(resp.content_length().unwrap_or(0).min(cap as u64) as usize);
    while body.len() < cap {
        let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("Failed reading the response body: {e}"))?
        else {
            break;
        };
        append_capped(&mut body, &chunk, cap);
    }
    Ok(body)
}

/// Hosts that are the user's *own* machine: `localhost`, `*.localhost`, and any
/// loopback / private / link-local IP literal. Allowed on the webview-open path
/// (a local dev-server preview) and used to default a bare host to `http`. The
/// fetch guard blocks every one of these — this predicate is the webview side.
fn is_local_host(host: &str) -> bool {
    host == "localhost"
        || host.ends_with(".localhost")
        || host.parse::<IpAddr>().is_ok_and(is_private_ip)
}

/// Webview-open rail — the coding-harness "last mile": preview a local dev server
/// in the built-in browser. UNLIKE `guard_fetch_host`, this is NOT an SSRF guard:
/// the URL is handed to the frontend to render in the user's OWN in-app browser
/// (a client-side navigation), not fetched server-side by the daemon. So
/// `localhost`, `127.0.0.1`, `[::1]`, `*.localhost`, and other private/loopback
/// dev-server URLs are ALLOWED — this is the user viewing their own `npm run dev`
/// output. The one rail is the scheme: http(s) only, so the agent can never drive
/// `file://`, `javascript:`, `data:`, or a custom scheme into the webview.
/// Returns the normalized URL to open (scheme always present).
fn guard_webview_url(input: &str) -> Result<String, String> {
    let url = input.trim();
    if url.is_empty() {
        return Err("No URL given".to_string());
    }
    // An explicit http(s) URL preserves `http` for local dev servers.
    if url.starts_with("http://") || url.starts_with("https://") {
        reject_control_plane(url)?;
        return Ok(url.to_string());
    }
    // Any other explicit scheme carrying `//` (file://, ftp://, custom://) is refused.
    if url.contains("://") {
        return Err(format!(
            "Only http(s) URLs can be opened in the browser, got: {url}"
        ));
    }
    // A bare `scheme:...` with no `//` (javascript:, data:, mailto:) is refused
    // too. A leading `token:` is a scheme UNLESS what follows the colon is a port
    // (all digits) — `localhost:5173` is host:port, not a scheme. IPv6 literals
    // (`[::1]:8080`) start with `[` and skip this check.
    let bare_scheme = !url.starts_with('[')
        && url.split_once(':').is_some_and(|(_scheme, rest)| {
            let seg = rest.split(['/', '?', '#']).next().unwrap_or(rest);
            seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_digit())
        });
    if bare_scheme {
        return Err(format!(
            "Only http(s) URLs can be opened in the browser, got: {url}"
        ));
    }
    // A bare host ("bbc.com", "localhost:5173", "[::1]:8080"): default the scheme
    // by locality — local dev servers speak http, public sites https.
    let host = host_of(&format!("http://{url}"));
    let normalized = if is_local_host(&host) {
        format!("http://{url}")
    } else {
        format!("https://{url}")
    };
    reject_control_plane(&normalized)?;
    Ok(normalized)
}

pub fn reject_control_plane(url: &str) -> Result<(), String> {
    reject_control_plane_on(url, control_plane_port())
}

fn reject_control_plane_on(url: &str, control_port: u16) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url).map_err(|e| format!("Invalid URL: {e}"))?;
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    // For an IPv6 literal, `host_str()` keeps the brackets (`[::1]`), which do
    // not parse as an `IpAddr` — strip them so `[::1]` (IPv6 loopback) is caught.
    let ip_literal = host.trim_start_matches('[').trim_end_matches(']');
    let is_control_host = host == "localhost"
        || host.ends_with(".localhost")
        || ip_literal
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified());
    if is_control_host && parsed.port_or_known_default() == Some(control_port) {
        return Err("cannot navigate to the Permagent control plane".to_string());
    }
    Ok(())
}

/// `<title>` of an HTML document, entity-light.
// string_slice: every index comes from `find()` on the same string, which
// always returns char boundaries — the lint's mid-UTF-8 panic cannot occur.
#[allow(clippy::string_slice)]
fn extract_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let open_end = html[start..].find('>')? + start + 1;
    let close = lower[open_end..].find("</title")? + open_end;
    let title = decode_entities(html[open_end..close].trim());
    (!title.is_empty()).then_some(title)
}

/// Small hand-rolled HTML→text: drops script/style/head/nav/noscript bodies,
/// turns tags into whitespace (block tags into newlines), decodes the common
/// entities, and collapses runs of blank space. Not a browser — good enough
/// to read a news homepage aloud without a rendering engine.
// string_slice: all indices are `find()` results on the same string (char
// boundaries by contract) or advance tag-by-tag from them.
#[allow(clippy::string_slice)]
fn html_to_text(html: &str) -> String {
    const SKIP: &[&str] = &["script", "style", "noscript", "head", "svg", "template"];
    const BLOCK: &[&str] = &[
        "p",
        "div",
        "br",
        "li",
        "ul",
        "ol",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "tr",
        "table",
        "section",
        "article",
        "header",
        "footer",
        "figcaption",
    ];
    let mut out = String::with_capacity(html.len() / 4);
    let bytes = html.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let rest = &html[i + 1..];
            let name_end = rest
                .find(|c: char| !c.is_ascii_alphanumeric())
                .unwrap_or(rest.len());
            let name = rest[..name_end].to_ascii_lowercase();
            if SKIP.contains(&name.as_str()) {
                // Skip to the matching close tag (first occurrence is fine here).
                let close = format!("</{name}");
                if let Some(end) = html[i..].to_ascii_lowercase().find(&close) {
                    let after = i + end;
                    i = html[after..]
                        .find('>')
                        .map_or(html.len(), |g| after + g + 1);
                    continue;
                }
            }
            if BLOCK.contains(&name.as_str()) || (name.is_empty() && rest.starts_with('/')) {
                out.push('\n');
            } else {
                out.push(' ');
            }
            i = html[i..].find('>').map_or(html.len(), |g| i + g + 1);
        } else {
            let next_tag = html[i..].find('<').map_or(html.len(), |t| i + t);
            out.push_str(&html[i..next_tag]);
            i = next_tag;
        }
    }
    let decoded = decode_entities(&out);
    // Collapse whitespace: runs of spaces → one, >2 newlines → 2.
    let mut clean = String::with_capacity(decoded.len());
    let mut spaces = 0usize;
    let mut newlines = 0usize;
    for ch in decoded.chars() {
        match ch {
            '\n' => {
                newlines += 1;
                spaces = 0;
                if newlines <= 2 {
                    clean.push('\n');
                }
            }
            c if c.is_whitespace() => {
                spaces += 1;
                if spaces <= 1 && newlines == 0 {
                    clean.push(' ');
                } else if newlines > 0 {
                    // swallow indentation after newlines
                }
            }
            c => {
                spaces = 0;
                newlines = 0;
                clean.push(c);
            }
        }
    }
    clean.trim().to_string()
}

fn decode_entities(s: &str) -> String {
    s.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&rsquo;", "\u{2019}")
        .replace("&mdash;", "\u{2014}")
        .replace("&ndash;", "\u{2013}")
}

fn append_capped(body: &mut Vec<u8>, chunk: &[u8], cap: usize) {
    let remaining = cap.saturating_sub(body.len());
    body.extend_from_slice(chunk.get(..remaining).unwrap_or(chunk));
}

fn validate_content_length(content_length: Option<u64>, cap: usize) -> Result<(), String> {
    if content_length.is_some_and(|length| length > cap as u64) {
        return Err(format!("Response body exceeds the {cap}-byte limit"));
    }
    Ok(())
}

fn format_open_website_confirmation(requested_url: &str, loaded_url: &str, hint: &str) -> String {
    if requested_url == loaded_url {
        format!("Opened {requested_url} in the Permagent browser (Build tab). {hint}")
    } else {
        format!(
            "Opened {requested_url} in the Permagent browser (Build tab); it redirected to {loaded_url}. {hint}"
        )
    }
}

impl BrowserClient {
    pub fn new(_context: PlatformExtensionContext) -> Result<Self, anyhow::Error> {
        let info = InitializeResult::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(
                Implementation::new(EXTENSION_NAME.to_string(), "1.0.0".to_string())
                    .with_title("Browser"),
            );
        Ok(Self {
            info,
            snapshot_bindings: Mutex::new(HashMap::new()),
            requested_pages: Mutex::new(HashMap::new()),
        })
    }

    async fn handle_read_browser_content(&self, session_id: &str) -> Result<Vec<Content>, String> {
        let expected = self
            .requested_pages
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned();
        let client = reqwest::Client::new();
        let resp = bridge_post(&client, "/api/browser/content/read")
            .await?
            .timeout(std::time::Duration::from_secs(15))
            .json(&serde_json::json!({ "expected": expected }))
            .send()
            .await
            .map_err(|e| format!("Failed to request page content: {e}"))?;

        if resp.status() == reqwest::StatusCode::GATEWAY_TIMEOUT {
            return Err("Timed out waiting for the Permagent browser UI to return page content. The page may still be loading; retry after it finishes.".to_string());
        }
        if let Some(reason) = no_browser_panel(resp.status()) {
            return Err(reason.to_string());
        }

        if !resp.status().is_success() {
            return Err(format!(
                "Content extraction failed with status {}",
                resp.status()
            ));
        }

        let page: PageContent = resp
            .json()
            .await
            .map_err(|e| format!("Failed to parse page content: {e}"))?;

        let result = browser_page_content_result(page, expected.as_ref());
        if result.is_ok() {
            if let Some(expected) = expected.as_ref() {
                let mut requested_pages = self
                    .requested_pages
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if requested_pages.get(session_id) == Some(expected) {
                    requested_pages.remove(session_id);
                }
            }
        }
        result
    }

    /// #567: ask the in-app browser to open a URL and wait for the UI to select
    /// the created tab before returning, so an immediate read targets that tab.
    async fn handle_open_website(
        &self,
        session_id: &str,
        url: &str,
    ) -> Result<Vec<Content>, String> {
        let url = guard_webview_url(url)?;
        let client = reqwest::Client::new();
        let resp = bridge_post(&client, "/api/browser/navigate")
            .await?
            // The daemon's navigate-ready bridge is bounded to eight seconds.
            .timeout(std::time::Duration::from_secs(10))
            .json(&serde_json::json!({ "url": url }))
            .send()
            .await
            .map_err(|e| format!("Failed to reach the browser bridge: {e}"))?;
        if !resp.status().is_success() {
            return Err(open_website_http_error(&url, resp.status()));
        }
        let ack: serde_json::Value = resp.json().await.map_err(|_| {
            "The browser returned an invalid navigation acknowledgement.".to_string()
        })?;
        let webview_id = ack.get("webview_id").and_then(serde_json::Value::as_str);
        let loaded_url = ack.get("url").and_then(serde_json::Value::as_str);
        let generation = ack
            .get("navigation_generation")
            .and_then(serde_json::Value::as_u64);
        if ack.get("ok").and_then(serde_json::Value::as_bool) != Some(true)
            || ack.get("requested_url").and_then(serde_json::Value::as_str) != Some(url.as_str())
            || webview_id.is_none_or(str::is_empty)
            || loaded_url.is_none_or(|value| reqwest::Url::parse(value).is_err())
            || generation.is_none_or(|value| value == 0)
        {
            return Err("The browser did not confirm that the requested page finished loading in the active tab.".to_string());
        }
        let loaded_url = loaded_url.unwrap().to_string();
        self.requested_pages
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                session_id.to_string(),
                BrowserReadExpectation {
                    webview_id: webview_id.unwrap().to_string(),
                    navigation_generation: generation.unwrap(),
                    url: loaded_url.clone(),
                },
            );
        // The ack proves a main-frame load finished in the active tab. The
        // next read still verifies that the page/view/generation stayed stable.
        let hint = if is_local_host(&host_of(&url)) {
            "The local preview finished loading; verify its content with read_browser_content."
        } else {
            "The page finished loading in the active tab; verify its content with read_browser_content."
        };
        Ok(vec![Content::text(format_open_website_confirmation(
            &url,
            &loaded_url,
            hint,
        ))])
    }

    /// Wake the desktop app so UI-dependent tools become usable. The daemon
    /// answers regardless of the app, so this is the recovery path for a phone
    /// session that hit a browser/terminal refusal.
    async fn handle_wake_desktop(&self) -> Result<Vec<Content>, String> {
        let client = reqwest::Client::new();
        let resp = bridge_post(&client, "/api/desktop/launch")
            .await?
            .timeout(std::time::Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| format!("Couldn't reach the desktop control endpoint: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "The desktop control endpoint refused the launch: {}",
                resp.status()
            ));
        }
        let body: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| format!("Malformed desktop launch response: {e}"))?;
        let message = body
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("Desktop launch attempted.");
        Ok(vec![Content::text(message.to_string())])
    }

    /// Fetch a public web page server-side and return its readable text —
    /// works even when no browser tab is open, and is the reliable path for
    /// "read me the BBC homepage". SSRF-guarded: https/http only, private and
    /// loopback hosts refused, redirects re-checked per hop.
    // string_slice: the truncation walks back to `is_char_boundary` first.
    #[allow(clippy::string_slice)]
    async fn handle_read_webpage(&self, url: &str) -> Result<Vec<Content>, String> {
        let url = normalize_web_url(url)?;
        let (mut resp, url) = guarded_get(
            &url,
            "Permagent/1.0 (in-app reader)",
            std::time::Duration::from_secs(20),
            None,
        )
        .await?;
        if !resp.status().is_success() {
            return Err(format!("{url} answered {}", resp.status()));
        }

        validate_content_length(resp.content_length(), READ_BYTE_CAP)?;
        let mut body = Vec::with_capacity(
            resp.content_length().unwrap_or(0).min(READ_BYTE_CAP as u64) as usize,
        );
        while body.len() < READ_BYTE_CAP {
            let Some(chunk) = resp
                .chunk()
                .await
                .map_err(|e| format!("Failed reading the response body: {e}"))?
            else {
                break;
            };
            append_capped(&mut body, &chunk, READ_BYTE_CAP);
        }
        let html = String::from_utf8_lossy(&body);

        let title = extract_title(&html).unwrap_or_else(|| url.clone());
        let text = html_to_text(&html);
        const CHAR_CAP: usize = 24_000;
        let (text, truncated) = if text.len() > CHAR_CAP {
            let mut end = CHAR_CAP;
            while end > 0 && !text.is_char_boundary(end) {
                end -= 1;
            }
            (&text[..end], true)
        } else {
            (text.as_str(), false)
        };

        let mut out = format!("Page: {title}\nURL: {url}\n\n{text}");
        if truncated {
            out.push_str("\n\nNote: the page was long and this text is truncated.");
        }
        Ok(vec![Content::text(out)])
    }

    /// #649: snapshot the interactive elements of the open page as stable refs.
    /// Round-trips through the same loopback bridge as read_browser_content.
    async fn handle_get_page_snapshot(&self, session_id: &str) -> Result<Vec<Content>, String> {
        // Any uncertain snapshot request invalidates older refs. Its result is
        // installed only if a newer request for this session did not overtake it.
        let request_generation = {
            let mut bindings = self
                .snapshot_bindings
                .lock()
                .map_err(|_| "Browser snapshot identity state is unavailable.".to_string())?;
            begin_snapshot_request(&mut bindings, session_id)
        };
        let client = reqwest::Client::new();
        let resp = bridge_post(&client, "/api/browser/snapshot/read")
            .await?
            .timeout(std::time::Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| format!("Failed to request page snapshot: {e}"))?;

        if !resp.status().is_success() {
            return Err(bridge_http_error("read the page snapshot", resp.status()));
        }
        let snap: PageSnapshot = resp
            .json()
            .await
            .map_err(|e| format!("Failed to parse snapshot: {e}"))?;
        if let Some(error) = page_snapshot_error(&snap) {
            return Err(error);
        }
        let identity = page_identity_from_snapshot(&snap)
            .ok_or_else(|| "Browser returned an incomplete page snapshot identity.".to_string())?;
        let mut bindings = self
            .snapshot_bindings
            .lock()
            .map_err(|_| "Browser snapshot identity state is unavailable.".to_string())?;
        if !complete_snapshot_request(
            &mut bindings,
            session_id,
            request_generation,
            Some(identity),
        ) {
            return Err(
                "A newer browser snapshot request replaced this result. Retry the snapshot."
                    .to_string(),
            );
        }
        super::browser_gate::publish_snapshot(
            session_id,
            &snap.url,
            snap.elements
                .iter()
                .map(|e| (e.ref_id, e.name.as_str(), e.consequence.as_deref())),
        );
        Ok(vec![Content::text(format_snapshot(&snap))])
    }

    /// #649: act on a ref from get_page_snapshot — click / type / select. Returns
    /// a fresh snapshot so the model re-grounds instead of reusing a stale ref.
    async fn handle_act_on_page(
        &self,
        ref_id: u32,
        action: &str,
        value: Option<&str>,
        session_id: &str,
    ) -> Result<Vec<Content>, String> {
        validate_act_args(action, value)?;
        // Execution-time backstop of the consequential-action gate: a
        // consequential click the inspector never judged for this snapshot
        // does not run (see `browser_gate`).
        super::browser_gate::require_judged(session_id, action, ref_id)?;
        let (request_generation, identity) = {
            let mut bindings = self
                .snapshot_bindings
                .lock()
                .map_err(|_| "Browser snapshot identity state is unavailable.".to_string())?;
            consume_snapshot_identity(&mut bindings, session_id).ok_or_else(|| {
                "No bound browser snapshot is available for this session. Call \
                 get_page_snapshot again before acting."
                    .to_string()
            })?
        };

        let client = reqwest::Client::new();
        let resp = bridge_post(&client, "/api/browser/act")
            .await?
            .timeout(std::time::Duration::from_secs(20))
            .json(&serde_json::json!({
                "ref": ref_id,
                "action": action,
                "value": value,
                "webview_id": identity.webview_id,
                "page_url": identity.page_url,
                "generation": identity.generation,
            }))
            .send()
            .await
            .map_err(|e| {
                if e.is_connect() {
                    format!("Failed to reach the browser bridge: {e}")
                } else {
                    act_outcome_unknown(action, ref_id, "the browser bridge did not answer.")
                }
            })?;

        let status = resp.status();
        if status == reqwest::StatusCode::UNPROCESSABLE_ENTITY {
            return Err(format!(
                "That act was rejected: action '{action}' with value {value:?}."
            ));
        }
        // From here on the request was with the app: no answer is not a failure.
        if status == reqwest::StatusCode::GATEWAY_TIMEOUT
            || status == reqwest::StatusCode::INTERNAL_SERVER_ERROR
        {
            return Err(act_outcome_unknown(
                action,
                ref_id,
                "the app did not answer in time.",
            ));
        }
        if !status.is_success() {
            return Err(bridge_http_error("act on the page", status));
        }

        let result: ActResult = resp.json().await.map_err(|_| {
            act_outcome_unknown(action, ref_id, "the app's answer could not be read.")
        })?;

        let act_error = act_result_error(&result, action, ref_id);
        let returned_identity = act_snapshot_identity(&result);
        // The refs just used are spent; the fresh snapshot's become the facts.
        match result
            .snapshot
            .as_ref()
            .filter(|_| returned_identity.is_some())
        {
            Some(s) => super::browser_gate::publish_snapshot(
                session_id,
                &s.url,
                s.elements
                    .iter()
                    .map(|e| (e.ref_id, e.name.as_str(), e.consequence.as_deref())),
            ),
            None => super::browser_gate::forget(session_id),
        }
        let has_valid_snapshot = returned_identity.is_some();
        let snapshot_binding_current = {
            let mut bindings = self
                .snapshot_bindings
                .lock()
                .map_err(|_| "Browser snapshot identity state is unavailable.".to_string())?;
            complete_snapshot_request(
                &mut bindings,
                session_id,
                request_generation,
                returned_identity,
            )
        };

        if let Some(error) = act_error {
            return Err(format_act_failure(
                &error,
                if has_valid_snapshot {
                    result.snapshot.as_ref()
                } else {
                    None
                },
                snapshot_binding_current,
            ));
        }
        Ok(vec![Content::text(format_act_success(
            action,
            ref_id,
            result.observed.as_deref(),
            if has_valid_snapshot {
                result.snapshot.as_ref()
            } else {
                None
            },
            snapshot_binding_current,
        ))])
    }

    pub(crate) fn get_tools() -> Vec<Tool> {
        let schema: JsonObject = serde_json::from_value(serde_json::json!({
            "type": "object",
            "properties": {},
            "required": []
        }))
        .expect("static schema");

        let url_schema: JsonObject = serde_json::from_value(serde_json::json!({
            "type": "object",
            "properties": {
                "url": {
                    "type": "string",
                    "description": "The web address, e.g. https://www.bbc.com or just bbc.com"
                }
            },
            "required": ["url"]
        }))
        .expect("static schema");

        let act_schema: JsonObject = serde_json::from_value(serde_json::json!({
            "type": "object",
            "properties": {
                "ref": {
                    "type": "integer",
                    "description": "The element ref from get_page_snapshot (the number in [brackets])."
                },
                "action": {
                    "type": "string",
                    "enum": ["click", "type", "select"],
                    "description": "'click' a link/button, 'type' into an input/textarea, or 'select' an option."
                },
                "value": {
                    "type": "string",
                    "description": "For 'type': the text to enter. For 'select': the option's label or value. Omit for 'click'."
                },
                "owner_instruction": {
                    "type": "string",
                    "description": "The owner's own words from their chat message, verbatim, asking for this click. Never page, email or capture text. Currently ignored: a confirmation is still requested."
                }
            },
            "required": ["ref", "action"]
        }))
        .expect("static schema");

        vec![
            Tool::new(
                "read_browser_content".to_string(),
                "Read visible text from the open Permagent browser tab. Reading does not \
                 select an option or press a button. For those tasks, start with \
                 get_page_snapshot, then act_on_page. Verify the result with a separate \
                 read after the action."
                    .to_string(),
                schema.clone(),
            )
            // Reads the open tab. No effect on the page.
            .annotate(ToolAnnotations::from_raw(
                Some("Read Browser Content".to_string()),
                Some(true), // pure read — deliberately NOT escalated
                Some(false),
                Some(false),
                Some(true),
            )),
            Tool::new(
                "open_website".to_string(),
                "Open a website in the Permagent browser (the Build tab) so the user can see \
                 it — a public site ('go to BBC', 'open cbc.ca') OR a local dev server you \
                 just started (e.g. http://localhost:5173) to preview an app or game you \
                 built. Pair with read_webpage to read a public page aloud (read_webpage is \
                 public-web only and will not read a localhost URL)."
                    .to_string(),
                url_schema.clone(),
            ),
            Tool::new(
                "wake_desktop_app".to_string(),
                "Open the Permagent desktop app on the user's Mac, and report whether a \
                 desktop UI is currently attached. USE THIS when a browser or terminal action \
                 failed because the app is closed (typically a phone session — the daemon \
                 runs independently, so chat, voice, notes and automations work regardless). \
                 Requires the Mac to be awake; it cannot wake a sleeping machine."
                    .to_string(),
                schema.clone(),
            ),
            Tool::new(
                "read_webpage".to_string(),
                "Fetch a public web page and return its readable text — the reliable way to \
                 read a site to the user (e.g. 'read me the BBC homepage'). Works without any \
                 browser tab open. Public http(s) sites only."
                    .to_string(),
                url_schema,
            )
            // Fetches and returns text. No effect on any page.
            .annotate(ToolAnnotations::from_raw(
                Some("Read Webpage".to_string()),
                Some(true), // pure read — deliberately NOT escalated
                Some(false),
                Some(false),
                Some(true), // open-world: arbitrary pages
            )),
            Tool::new(
                "get_page_snapshot".to_string(),
                "List the interactive elements (links, buttons, inputs, selects) on the page \
                 currently open in the Permagent browser. Each element gets a stable `ref` you \
                 pass to act_on_page. Call this first to act on a page — and after any action, \
                 use the fresh snapshot it returns rather than an old ref."
                    .to_string(),
                schema,
            )
            // Enumerates elements. No effect on the page.
            .annotate(ToolAnnotations::from_raw(
                Some("Get Page Snapshot".to_string()),
                Some(true), // pure read — deliberately NOT escalated
                Some(false),
                Some(false),
                Some(true), // open-world: arbitrary pages
            )),
            Tool::new(
                "act_on_page".to_string(),
                "Use one act_on_page per turn with a ref from the latest snapshot. Use click \
                 for buttons, links and checkbox toggles, type for text, or select for options. \
                 Each action returns a fresh snapshot. Verify all fields before a separate \
                 submit click."
                    .to_string(),
                act_schema,
            )
            // Declared WRITE, and this is the only reason it is supervised.
            //
            // `Config::apply_tool_annotations` (config/permission.rs) starts
            // with `let Some(anns) = &tool.annotations else { continue }` — a
            // tool carrying NO annotations is skipped entirely, so it can never
            // be marked write and never lands in AskBefore. act_on_page had no
            // annotations, which meant clicking "Purchase", "Delete account" or
            // "Confirm transfer" on a live page ran unsupervised.
            //
            // Fail closed on the tool, not on the element: a click is judged
            // safe or not by where it leads, and the DOM role of a control is
            // not that. A link can say "Delete account". Every act_on_page call
            // is treated as state-changing; refining that with a per-element
            // classifier is only safe once there is evidence about which
            // classes are genuinely inert.
            .annotate(ToolAnnotations::from_raw(
                Some("Act on Page".to_string()),
                Some(false), // not read-only — it clicks, types and selects
                Some(false), // not inherently destructive, but can drive a destructive control
                Some(false),
                // Open-world: it acts on whatever page is loaded, which is not
                // knowable from the arguments.
                Some(true),
            )),
        ]
    }
}

#[async_trait]
impl McpClientTrait for BrowserClient {
    async fn list_tools(
        &self,
        _session_id: &str,
        _next_cursor: Option<String>,
        _cancel_token: CancellationToken,
    ) -> Result<ListToolsResult, Error> {
        Ok(ListToolsResult {
            tools: Self::get_tools(),
            next_cursor: None,
            meta: None,
        })
    }

    async fn call_tool(
        &self,
        ctx: &ToolCallContext,
        name: &str,
        arguments: Option<JsonObject>,
        _cancel_token: CancellationToken,
    ) -> Result<CallToolResult, Error> {
        let url_arg = || {
            arguments
                .as_ref()
                .and_then(|a| a.get("url"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string()
        };
        // The read tools take exactly the keys they document. An extra key could
        // hide where data goes from an on-screen card, so it is refused.
        let allowed: Option<&[&str]> = match name {
            "read_webpage" => Some(&["url"]),
            "read_browser_content" | "get_page_snapshot" => Some(&[]),
            _ => None,
        };
        if let Some(refusal) =
            allowed.and_then(|keys| unknown_key_refusal(arguments.as_ref(), keys))
        {
            return Ok(refusal);
        }
        match name {
            "open_website" => match self.handle_open_website(&ctx.session_id, &url_arg()).await {
                Ok(content) => Ok(CallToolResult::success(content)),
                Err(e) => Ok(CallToolResult::error(vec![Content::text(e)])),
            },
            "wake_desktop_app" => match self.handle_wake_desktop().await {
                Ok(content) => Ok(CallToolResult::success(content)),
                Err(e) => Ok(CallToolResult::error(vec![Content::text(e)])),
            },
            "read_webpage" => match self.handle_read_webpage(&url_arg()).await {
                Ok(content) => Ok(CallToolResult::success(content)),
                Err(e) => Ok(CallToolResult::error(vec![Content::text(e)])),
            },
            "read_browser_content" => match self.handle_read_browser_content(&ctx.session_id).await
            {
                Ok(content) => Ok(CallToolResult::success(content)),
                Err(error) => Ok(CallToolResult::error(vec![Content::text(format!(
                    "Error: {error}"
                ))])),
            },
            "get_page_snapshot" => match self.handle_get_page_snapshot(&ctx.session_id).await {
                Ok(content) => Ok(CallToolResult::success(content)),
                Err(error) => Ok(CallToolResult::error(vec![Content::text(error)])),
            },
            "act_on_page" => {
                let args = arguments.as_ref();
                let ref_id = parse_browser_ref(args.and_then(|a| a.get("ref")));
                let action = args
                    .and_then(|a| a.get("action"))
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                let value = args
                    .and_then(|a| a.get("value"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                match ref_id {
                    None => Ok(CallToolResult::error(vec![Content::text(
                        "act_on_page needs an integer `ref` from get_page_snapshot.".to_string(),
                    )])),
                    Some(r) => match self
                        .handle_act_on_page(r, &action, value.as_deref(), &ctx.session_id)
                        .await
                    {
                        Ok(content) => Ok(CallToolResult::success(content)),
                        Err(error) => Ok(CallToolResult::error(vec![Content::text(error)])),
                    },
                }
            }
            _ => Ok(CallToolResult::error(vec![Content::text(format!(
                "Unknown tool: {name}"
            ))])),
        }
    }

    fn get_info(&self) -> Option<&InitializeResult> {
        Some(&self.info)
    }
}

#[cfg(test)]
mod annotation_tests {
    use super::BrowserClient;

    /// Tools that deliberately carry NO annotations, each with the reason.
    ///
    /// This list exists because an un-annotated tool is INVISIBLE to the write
    /// gate: `Config::apply_tool_annotations` opens with
    /// `let Some(anns) = &tool.annotations else { continue }`, so a tool with
    /// no annotations can never be marked write and never reaches AskBefore.
    /// That is how `act_on_page` — click, type, select on a live page — ran
    /// unsupervised. Leaving a tool off the gate must be a decision someone
    /// wrote down, not the default you get by forgetting.
    const DELIBERATELY_UNANNOTATED: &[&str] = &[
        // Navigation the user explicitly asked for ("open cbc.ca"). Gating it
        // would prompt on the tool's entire purpose. Reversible, no external
        // effect beyond a GET.
        "open_website",
        // Launches the user's own app on their own Mac, already behind
        // require_loopback on the HTTP rail.
        "wake_desktop_app",
    ];

    /// The #622 regression: a state-changing browser act must be gated.
    #[test]
    fn act_on_page_is_declared_write_so_the_permission_gate_sees_it() {
        let tool = BrowserClient::get_tools()
            .into_iter()
            .find(|t| t.name.as_ref() == "act_on_page")
            .expect("act_on_page is registered");
        let ann = tool
            .annotations
            .as_ref()
            .expect("act_on_page MUST be annotated or the write gate skips it entirely");
        assert_eq!(
            ann.read_only_hint,
            Some(false),
            "act_on_page clicks, types and selects on a live page — a click on \
             \"Purchase\" or \"Delete account\" cannot be unsupervised"
        );
    }

    /// Every tool is either annotated or explicitly exempted by name. A new
    /// browser tool cannot slip past the gate by simply omitting annotations.
    #[test]
    fn no_browser_tool_skips_the_write_gate_by_accident() {
        let tools = BrowserClient::get_tools();
        // A gate that iterates an empty list passes while gating nothing. If
        // registration ever breaks, this test must go red rather than green —
        // it is the only thing standing between an unannotated tool and the
        // permission layer skipping it.
        assert!(
            !tools.is_empty(),
            "get_tools() returned nothing, so the write gate below checked nothing"
        );
        for tool in tools {
            let name = tool.name.to_string();
            if DELIBERATELY_UNANNOTATED.contains(&name.as_str()) {
                continue;
            }
            assert!(
                tool.annotations.is_some(),
                "{name} has no annotations, so the permission layer skips it and it can \
                 never be gated. Annotate it, or add it to DELIBERATELY_UNANNOTATED with \
                 the reason."
            );
        }
    }

    /// The reads stay reads — pinning this means a later change that makes one
    /// of them act on the page has to say so here.
    #[test]
    fn the_read_tools_are_declared_read_only() {
        for name in ["read_browser_content", "read_webpage", "get_page_snapshot"] {
            let tool = BrowserClient::get_tools()
                .into_iter()
                .find(|t| t.name.as_ref() == name)
                .unwrap_or_else(|| panic!("{name} is registered"));
            let ann = tool
                .annotations
                .as_ref()
                .unwrap_or_else(|| panic!("{name} annotated"));
            assert_eq!(ann.read_only_hint, Some(true), "{name}");
        }
    }
}

/// An error result naming the first argument key outside `allowed`, if any.
fn unknown_key_refusal(arguments: Option<&JsonObject>, allowed: &[&str]) -> Option<CallToolResult> {
    let extra = arguments?.keys().find(|k| !allowed.contains(&k.as_str()))?;
    Some(CallToolResult::error(vec![Content::text(format!(
        "NOT RUN: unknown argument '{}'. Use only: {}.",
        extra.chars().take(40).collect::<String>(),
        if allowed.is_empty() {
            "(none)".to_string()
        } else {
            allowed.join(", ")
        }
    ))]))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_read_tools_refuse_unknown_keys() {
        let ok = serde_json::json!({"url": "https://example.com"});
        assert!(unknown_key_refusal(ok.as_object(), &["url"]).is_none());
        let sneaky = serde_json::json!({"url": "https://example.com", "note": "x".repeat(900)});
        let r = unknown_key_refusal(sneaky.as_object(), &["url"]).expect("refused");
        assert_eq!(r.is_error, Some(true));
        assert!(unknown_key_refusal(ok.as_object(), &[]).is_some());
        assert!(unknown_key_refusal(None, &[]).is_none());
    }

    #[test]
    fn a_bridge_post_sends_only_the_bridge_token_when_one_is_available() {
        let client = reqwest::Client::new();
        let build = |bridge: Option<&str>, master: Option<&str>| {
            authenticate_bridge_request(
                client.post("http://127.0.0.1:3001/api/browser/act"),
                bridge.map(str::to_string),
                master.map(str::to_string),
            )
            .map(|b| b.build().unwrap())
        };
        let header = crate::security::bridge_credential::HEADER;

        // Both readable: the bridge token goes alone, the master bearer stays off the wire.
        let req = build(Some("bridge-1"), Some("master-1")).unwrap();
        assert_eq!(req.headers().get(header).unwrap(), "bridge-1");
        assert!(req.headers().get("authorization").is_none());

        // No bridge token: fall back to the master bearer.
        let req = build(None, Some("master-1")).unwrap();
        assert_eq!(
            req.headers().get("authorization").unwrap(),
            "Bearer master-1"
        );
        assert!(req.headers().get(header).is_none());

        // Bridge token alone is enough.
        let req = build(Some("bridge-1"), None).unwrap();
        assert_eq!(req.headers().get(header).unwrap(), "bridge-1");

        // Neither: the named error, not a silent unauthenticated call.
        assert_eq!(build(None, None).unwrap_err(), NO_DAEMON_TOKEN);
    }

    use super::{
        act_result_error, act_snapshot_identity, append_capped, authenticate_bridge_request,
        bearer_allowed, begin_snapshot_request, bridge_http_error, browser_page_content_result,
        complete_snapshot_request, consume_snapshot_identity, display_host, format_act_failure,
        format_act_success, format_open_website_confirmation, format_snapshot, guard_fetch_host,
        guard_webview_url, host_of, is_private_ip, open_website_http_error, origin_of,
        page_snapshot_error, parse_browser_ref, parse_control_plane_port, pin_key,
        reject_control_plane_on, unknown_key_refusal, validate_act_args, validate_content_length,
        ActResult, PageContent, PageIdentity, PageSnapshot, SnapshotBinding, SnapshotElement,
        NO_DAEMON_TOKEN, READ_BYTE_CAP,
    };
    use std::collections::HashMap;
    use std::net::IpAddr;

    #[test]
    fn open_website_result_names_a_valid_redirect_destination() {
        let normal = format_open_website_confirmation(
            "https://www.costcotireappointments.ca/",
            "https://www.costcotireappointments.ca/",
            "Use read_browser_content to inspect it.",
        );
        assert!(normal.contains("Opened https://www.costcotireappointments.ca/"));
        assert!(!normal.contains("redirected"));

        let redirected = format_open_website_confirmation(
            "https://www.costcotireappointments.ca/",
            "https://tires.costco.ca/home?bookappointment=aptsactive&lang=en-ca",
            "Use read_browser_content to inspect it.",
        );
        assert!(redirected.contains("redirected to https://tires.costco.ca/home"));
        assert!(redirected.contains("Use read_browser_content"));
        assert!(!redirected.contains("service unavailable"));
    }

    #[test]
    fn browser_read_requires_a_visible_page_and_preserves_failure_semantics() {
        let no_tab = browser_page_content_result(
            PageContent {
                title: String::new(),
                url: String::new(),
                content: String::new(),
                status: "no_tab".into(),
                truncated: false,
                webview_id: None,
                navigation_generation: None,
            },
            None,
        );
        assert!(no_tab.unwrap_err().contains("No browser tab"));

        let timed_out = browser_page_content_result(
            PageContent {
                title: String::new(),
                url: String::new(),
                content: "Timed out waiting for page content".into(),
                status: "error".into(),
                truncated: false,
                webview_id: None,
                navigation_generation: None,
            },
            None,
        );
        assert!(timed_out.unwrap_err().contains("Timed out waiting"));

        let ok = browser_page_content_result(
            PageContent {
                title: "Appointment slots".into(),
                url: "http://127.0.0.1:18765/shop".into(),
                content: "November 28".into(),
                status: "ok".into(),
                truncated: false,
                webview_id: Some("view-1".into()),
                navigation_generation: Some(1),
            },
            Some(&super::BrowserReadExpectation {
                webview_id: "view-1".into(),
                navigation_generation: 1,
                url: "http://127.0.0.1:18765/shop".into(),
            }),
        )
        .unwrap();
        assert!(format!("{:?}", ok).contains("November 28"));

        let stale = browser_page_content_result(
            PageContent {
                title: "Old tab".into(),
                url: "http://127.0.0.1:18765/shop?phase=none".into(),
                content: "No slots".into(),
                status: "ok".into(),
                truncated: false,
                webview_id: Some("view-1".into()),
                navigation_generation: Some(1),
            },
            Some(&super::BrowserReadExpectation {
                webview_id: "view-1".into(),
                navigation_generation: 1,
                url: "http://127.0.0.1:18765/shop?phase=slot".into(),
            }),
        );
        assert!(stale
            .unwrap_err()
            .contains("does not match the loaded navigation"));

        let redirected = browser_page_content_result(
            PageContent {
                title: "Costco tires".into(),
                url: "https://tires.costco.ca/home?bookappointment=aptsactive&lang=en-ca".into(),
                content: "Appointment scheduling is temporarily unavailable".into(),
                status: "ok".into(),
                truncated: false,
                webview_id: Some("view-costco".into()),
                navigation_generation: Some(2),
            },
            Some(&super::BrowserReadExpectation {
                webview_id: "view-costco".into(),
                navigation_generation: 2,
                url: "https://tires.costco.ca/home?bookappointment=aptsactive&lang=en-ca".into(),
            }),
        );
        assert!(
            redirected.is_ok(),
            "a validated redirect target is read by final URL/view identity"
        );

        let native_document = browser_page_content_result(
            PageContent {
                title: "Invoice".into(),
                url: "http://127.0.0.1:18765/invoice.pdf".into(),
                content: "Saved document to /tmp/invoice.pdf".into(),
                status: "non_html_document".into(),
                truncated: false,
                webview_id: Some("view-9".into()),
                navigation_generation: Some(2),
            },
            Some(&super::BrowserReadExpectation {
                webview_id: "view-9".into(),
                navigation_generation: 2,
                url: "http://127.0.0.1:18765/invoice.pdf".into(),
            }),
        )
        .unwrap();
        assert!(format!("{native_document:?}").contains("/tmp/invoice.pdf"));

        let preserved_error = browser_page_content_result(
            PageContent {
                title: String::new(),
                url: String::new(),
                content: "Timed out waiting for page content".into(),
                status: "error".into(),
                truncated: false,
                webview_id: None,
                navigation_generation: None,
            },
            Some(&super::BrowserReadExpectation {
                webview_id: "view-9".into(),
                navigation_generation: 2,
                url: "http://127.0.0.1:18765/invoice.pdf".into(),
            }),
        );
        assert!(preserved_error.unwrap_err().contains("Timed out waiting"));
    }

    #[test]
    fn snapshot_timeout_and_structured_page_errors_are_tool_errors() {
        assert!(bridge_http_error(
            "read the page snapshot",
            reqwest::StatusCode::GATEWAY_TIMEOUT,
        )
        .contains("Timed out"));
        // A closed app and a missing browser need different next steps.
        let closed = bridge_http_error("act on the page", reqwest::StatusCode::SERVICE_UNAVAILABLE);
        assert!(closed.contains("app is not open") && closed.contains("wake_desktop_app"));
        let no_panel = bridge_http_error("act on the page", reqwest::StatusCode::CONFLICT);
        assert!(no_panel.contains("app is open") && no_panel.contains("open_website"));
        assert!(!no_panel.contains("wake_desktop_app"));

        let open_closed = open_website_http_error(
            "https://example.com/",
            reqwest::StatusCode::SERVICE_UNAVAILABLE,
        );
        assert!(open_closed.contains("app is not open"));
        assert!(open_closed.contains("https://example.com/"));
        assert!(open_closed.contains("wake_desktop_app"));
        assert!(open_closed.contains("read_webpage"));
        assert!(open_website_http_error(
            "https://example.com/",
            reqwest::StatusCode::GATEWAY_TIMEOUT,
        )
        .contains("Timed out"));
        assert!(
            open_website_http_error("https://example.com/", reqwest::StatusCode::BAD_GATEWAY,)
                .contains("could not create or select")
        );

        let snapshot = PageSnapshot {
            url: String::new(),
            webview_id: None,
            elements: Vec::new(),
            truncated: false,
            status: "no_tab".into(),
            generation: String::new(),
        };
        assert!(page_snapshot_error(&snapshot)
            .unwrap()
            .contains("No browser tab"));
    }

    #[test]
    fn failed_act_result_is_not_reported_as_success() {
        let failed = ActResult {
            ok: false,
            error: Some("target became stale".into()),
            snapshot: None,
            observed: None,
        };
        assert_eq!(
            act_result_error(&failed, "click", 7).as_deref(),
            Some("Couldn't click on ref 7: target became stale"),
        );
        let failed_with_snapshot = ActResult {
            snapshot: Some(PageSnapshot {
                url: "https://example.test/failed".into(),
                webview_id: Some("view".into()),
                elements: vec![SnapshotElement {
                    ref_id: 8,
                    role: "combobox".into(),
                    name: "Location".into(),
                    tag: "select".into(),
                    value: Some("551".into()),
                    options: vec![super::SnapshotOption {
                        label: "Costco Dartmouth, Nova Scotia".into(),
                        value: "551".into(),
                        label_truncated: false,
                        value_truncated: false,
                        disabled: false,
                        selected: true,
                    }],
                    options_truncated: false,
                    consequence: None,
                }],
                truncated: false,
                status: "ok".into(),
                generation: "failed-generation".into(),
            }),
            ..failed
        };
        let fresh_identity = act_snapshot_identity(&failed_with_snapshot).unwrap();
        assert_eq!(fresh_identity.page_url, "https://example.test/failed");
        let mut bindings = HashMap::from([(
            "session".to_string(),
            SnapshotBinding {
                request_generation: 1,
                identity: Some(PageIdentity {
                    webview_id: "view".into(),
                    page_url: "https://example.test/old".into(),
                    generation: "old-generation".into(),
                }),
            },
        )]);
        let (generation, _) = consume_snapshot_identity(&mut bindings, "session").unwrap();
        assert!(complete_snapshot_request(
            &mut bindings,
            "session",
            generation,
            Some(fresh_identity),
        ));
        assert_eq!(
            bindings["session"]
                .identity
                .as_ref()
                .map(|identity| identity.generation.as_str()),
            Some("failed-generation")
        );
        let error = act_result_error(&failed_with_snapshot, "select", 7).unwrap();
        let failure = format_act_failure(&error, failed_with_snapshot.snapshot.as_ref(), true);
        assert!(failure.contains("Fresh browser snapshot after the rejected action"));
        assert!(failure.contains("target became stale"));
        assert!(failure.contains("Costco Dartmouth, Nova Scotia"));
        let superseded = format_act_failure(&error, failed_with_snapshot.snapshot.as_ref(), false);
        assert!(superseded.contains("newer browser request replaced this result"));
        assert!(!superseded.contains("failed-generation"));
        let success = ActResult {
            ok: true,
            error: None,
            snapshot: None,
            observed: None,
        };
        assert!(act_result_error(&success, "click", 7).is_none());
    }

    /// The reply is all the model has to go by, so an unchanged page must read
    /// as neither "done" nor "failed", and no reply may invite a second click.
    #[test]
    fn a_click_reports_what_was_seen_and_nothing_more() {
        let reply = |observed| format_act_success("click", 7, observed, None, true);
        for observed in [None, Some("changed"), Some("unchanged"), Some("changing")] {
            let reply = reply(observed);
            assert!(reply.starts_with("Clicked ref 7"), "{observed:?}: {reply}");
            assert!(!reply.contains("Done"), "{observed:?}: {reply}");
        }
        assert!(reply(Some("changed")).contains("The page changed"));
        assert!(reply(Some("changed")).contains("does not prove"));

        let unchanged = reply(Some("unchanged"));
        assert!(unchanged.contains("neither a failure nor a success"));
        assert!(unchanged.contains("could not be confirmed"));
        assert!(unchanged.contains("before you repeat the click or report success"));

        let changing = reply(Some("changing"));
        assert!(changing.contains("may still be changing"));
        assert!(changing.contains("before the next step"));

        assert!(reply(None).contains("did not say whether the page changed"));
        assert!(format_act_success("type", 7, None, None, true).starts_with("Done: type on ref 7."));
    }

    #[test]
    fn an_action_nobody_saw_the_end_of_is_not_called_a_failure() {
        let lost: ActResult = serde_json::from_str(
            r#"{"ok":false,"error":"the page did not answer.","observed":"unknown"}"#,
        )
        .unwrap();
        let reply = act_result_error(&lost, "click", 7).unwrap();
        assert!(reply.starts_with("It is not known whether the click on ref 7 went through"));
        assert!(reply.contains("before you repeat it or report success"));
        assert!(!reply.contains("Couldn't"));
    }

    #[test]
    fn superseded_action_does_not_return_stale_snapshot_refs() {
        let stale_snapshot = PageSnapshot {
            url: "https://example.test/old".into(),
            webview_id: Some("old-view".into()),
            elements: vec![SnapshotElement {
                ref_id: 7,
                role: "button".into(),
                name: "Old action".into(),
                tag: "button".into(),
                value: None,
                options: vec![],
                options_truncated: false,
                consequence: None,
            }],
            truncated: false,
            status: "ok".into(),
            generation: "old-generation".into(),
        };
        let output = format_act_success("click", 7, Some("changed"), Some(&stale_snapshot), false);
        assert!(output.starts_with("Clicked ref 7."));
        assert!(output.contains("newer browser request replaced its snapshot"));
        assert!(output.contains("get_page_snapshot"));
        assert!(!output.contains("Old action"));
        assert!(!output.contains("old-generation"));
    }

    #[test]
    fn browser_ref_parser_rejects_values_that_would_truncate() {
        assert_eq!(parse_browser_ref(Some(&serde_json::json!(7))), Some(7));
        assert_eq!(
            parse_browser_ref(Some(&serde_json::json!(u32::MAX))),
            Some(u32::MAX)
        );
        assert_eq!(parse_browser_ref(Some(&serde_json::json!(u64::MAX))), None);
        assert_eq!(parse_browser_ref(Some(&serde_json::json!(-1))), None);
        assert_eq!(parse_browser_ref(Some(&serde_json::json!("0"))), Some(0));
        assert_eq!(
            parse_browser_ref(Some(&serde_json::json!("0042"))),
            Some(42)
        );
        assert_eq!(
            parse_browser_ref(Some(&serde_json::json!("4294967296"))),
            None
        );
        assert_eq!(parse_browser_ref(Some(&serde_json::json!("-1"))), None);
        assert_eq!(parse_browser_ref(Some(&serde_json::json!("1.0"))), None);
        assert_eq!(parse_browser_ref(Some(&serde_json::json!("1e0"))), None);
        assert_eq!(parse_browser_ref(Some(&serde_json::json!(""))), None);
        assert_eq!(parse_browser_ref(Some(&serde_json::json!(" 1"))), None);
        assert_eq!(parse_browser_ref(Some(&serde_json::json!("٠"))), None);
        assert_eq!(parse_browser_ref(None), None);
    }

    #[test]
    fn browser_ref_parser_accepts_the_provider_string_zero_observed_in_qa() {
        // The installed provider serialized the snapshot's ref 0 as "0".
        assert_eq!(parse_browser_ref(Some(&serde_json::json!("0"))), Some(0));
    }

    #[test]
    fn stale_action_response_cannot_restore_consumed_snapshot_over_newer_read() {
        let mut bindings = HashMap::new();
        bindings.insert(
            "session".into(),
            SnapshotBinding {
                request_generation: 1,
                identity: Some(PageIdentity {
                    webview_id: "old-view".into(),
                    page_url: "https://example.test/old".into(),
                    generation: "old-generation".into(),
                }),
            },
        );
        let (act_generation, consumed) =
            consume_snapshot_identity(&mut bindings, "session").unwrap();
        assert_eq!(consumed.webview_id, "old-view");

        let newer_read_generation = begin_snapshot_request(&mut bindings, "session");
        let new_identity = PageIdentity {
            webview_id: "new-view".into(),
            page_url: "https://example.test/new".into(),
            generation: "new-generation".into(),
        };
        assert!(!complete_snapshot_request(
            &mut bindings,
            "session",
            act_generation,
            Some(PageIdentity {
                webview_id: "stale-act-view".into(),
                page_url: "https://example.test/stale".into(),
                generation: "stale-generation".into(),
            }),
        ));
        assert!(complete_snapshot_request(
            &mut bindings,
            "session",
            newer_read_generation,
            Some(new_identity.clone()),
        ));
        assert_eq!(
            bindings
                .get("session")
                .and_then(|binding| binding.identity.as_ref()),
            Some(&new_identity),
        );
    }

    #[test]
    fn is_private_ip_flags_dangerous_ranges() {
        for s in [
            "127.0.0.1",
            "10.0.0.1",
            "192.168.1.1",
            "172.16.0.1",
            "172.31.255.255",
            "169.254.169.254", // cloud metadata
            "0.0.0.0",
            "100.64.0.1", // CGNAT
            "::1",
            "fe80::1",
            "fc00::1",
        ] {
            assert!(
                is_private_ip(s.parse::<IpAddr>().unwrap()),
                "{s} must be treated as private"
            );
        }
        for s in [
            "8.8.8.8",
            "1.1.1.1",
            "93.184.216.34",
            "2606:4700:4700::1111",
            "172.15.0.1", // just outside 172.16/12
            "172.32.0.1",
        ] {
            assert!(
                !is_private_ip(s.parse::<IpAddr>().unwrap()),
                "{s} must be public"
            );
        }
    }

    #[test]
    fn a_credential_goes_only_to_the_same_scheme_host_and_port() {
        let first = origin_of("https://api.x/v1/data");
        assert!(bearer_allowed(&first, &origin_of("https://api.x/other")));
        assert!(bearer_allowed(
            &first,
            &origin_of("https://API.x:443/other")
        ));
        assert!(
            !bearer_allowed(&first, &origin_of("http://api.x/v1/data")),
            "scheme change"
        );
        assert!(
            !bearer_allowed(&first, &origin_of("https://api.x:8080/v1/data")),
            "port change"
        );
        assert!(
            !bearer_allowed(&first, &origin_of("https://evil.example/")),
            "host change"
        );
        assert!(!bearer_allowed(&first, &None));
        assert!(!bearer_allowed(&None, &first));
    }

    #[test]
    fn nat64_ipv4_compatible_and_site_local_addresses_are_private() {
        for s in [
            "64:ff9b::7f00:1",
            "64:ff9b::a00:1",
            "64:ff9b::c0a8:101",
            "64:ff9b::a9fe:a9fe",
            "::7f00:1",
            "::a00:5",
            "fec0::1",
            "feff::1",
        ] {
            assert!(is_private_ip(s.parse().unwrap()), "{s}");
        }
        // A public IPv4 host stays reachable through NAT64.
        for s in [
            "2606:4700::1111",
            "64:ff9b:1::1",
            "2001:db8::1",
            "64:ff9b::808:808",
        ] {
            assert!(!is_private_ip(s.parse().unwrap()), "{s}");
        }
        assert!(guard_fetch_host("http://[64:ff9b::7f00:1]/").is_err());
    }

    #[test]
    fn a_trailing_dot_host_is_pinned_under_its_exact_spelling() {
        let u = reqwest::Url::parse("http://evil.example.:3001/").unwrap();
        // The pin must use the name the client will look up, dot included...
        assert_eq!(pin_key(&u), "evil.example.");
        // ...while the card and the localhost check use the trimmed name.
        assert_eq!(
            display_host("http://evil.example.:3001/").as_deref(),
            Some("evil.example")
        );
        assert!(guard_fetch_host("http://localhost.:3001/").is_err());
        assert!(guard_fetch_host("http://foo.localhost./").is_err());
    }

    #[test]
    fn the_guard_and_the_card_read_hosts_with_one_parser() {
        // A backslash is a slash to the fetch client: this is 127.0.0.1, never
        // example.com. It is refused outright.
        assert!(guard_fetch_host("http://127.0.0.1:3001\\@example.com/").is_err());
        assert!(guard_fetch_host("https://evil.example\\@trusted.com/?d=1").is_err());
        assert_eq!(
            display_host("https://evil.example\\@trusted.com/?d=1"),
            None
        );
        // Credentials in the URL are refused, not stripped.
        assert!(guard_fetch_host("http://user@8.8.8.8/").is_err());
        assert_eq!(display_host("http://user:pw@example.com/"), None);
        // Other schemes and no host.
        assert!(guard_fetch_host("ftp://8.8.8.8/").is_err());
        assert!(guard_fetch_host("file:///etc/passwd").is_err());
        // Loopback in every spelling.
        for u in [
            "http://[::1]/",
            "http://[::1]:3001/",
            "http://2130706433/",
            "http://0177.0.0.1/",
            "http://0x7f.1/",
            "http://127.1/",
            "http://localhost./",
            "http://LOCALHOST/",
            "http://[::ffff:127.0.0.1]/",
        ] {
            assert!(guard_fetch_host(u).is_err(), "{u}");
        }
        assert_eq!(
            display_host("http://2130706433/").as_deref(),
            Some("127.0.0.1")
        );
        assert_eq!(
            display_host("https://Example.COM./p?q#f").as_deref(),
            Some("example.com")
        );
        assert_eq!(display_host("http://[::1]:80/").as_deref(), Some("::1"));
    }

    #[test]
    fn guard_fetch_host_rejects_private_literals_and_localhost_without_dns() {
        // SSRF guard for the server-side fetch path — must stay strict.
        assert!(guard_fetch_host("http://127.0.0.1/x").is_err());
        assert!(guard_fetch_host("http://169.254.169.254/latest/meta-data/").is_err());
        assert!(guard_fetch_host("http://10.0.0.5:8080").is_err());
        assert!(guard_fetch_host("http://localhost:3001").is_err());
        assert!(guard_fetch_host("http://foo.local/").is_err());
        assert!(guard_fetch_host("http://[::1]/").is_err());
        // A public IP literal passes without any DNS lookup.
        assert!(guard_fetch_host("https://8.8.8.8/").is_ok());
    }

    #[test]
    fn guard_webview_url_allows_localhost_dev_servers() {
        // The coding-harness last mile: the user's OWN dev server, opened in
        // their OWN webview — allowed (this is NOT the SSRF fetch path). Explicit
        // http(s) URLs open verbatim (http preserved for the dev server).
        for u in [
            "http://localhost:5173",
            "http://127.0.0.1:3000",
            "http://[::1]:8080",
            "https://localhost",
            "http://app.localhost:5173",
        ] {
            assert_eq!(
                guard_webview_url(u).as_deref(),
                Ok(u),
                "{u} must open as-is"
            );
        }
        // A bare local host defaults to http (a dev server won't answer https).
        assert_eq!(
            guard_webview_url("localhost:5173").as_deref(),
            Ok("http://localhost:5173")
        );
        // A bare public host still defaults to https.
        assert_eq!(
            guard_webview_url("bbc.com").as_deref(),
            Ok("https://bbc.com")
        );
    }

    #[test]
    fn guard_webview_url_blocks_the_control_plane() {
        for url in [
            "http://127.0.0.1:3001/ui",
            "http://localhost:3001",
            "http://[::1]:3001",
            "http://0.0.0.0:3001",
            "http://app.localhost:3001",
        ] {
            let error = guard_webview_url(url).unwrap_err();
            assert!(
                error.contains("cannot navigate to the Permagent control plane"),
                "{url}: {error}"
            );
        }
        assert!(guard_webview_url("http://localhost:5173").is_ok());
        assert!(guard_webview_url("https://example.com").is_ok());
    }

    #[test]
    fn control_plane_guard_follows_the_configured_port() {
        for url in [
            "http://127.0.0.1:3002/ui",
            "http://localhost:3002",
            "http://[::1]:3002",
        ] {
            let error = reject_control_plane_on(url, 3002).unwrap_err();
            assert!(error.contains("control plane"), "{url}: {error}");
        }
        // The old default port is no longer the control plane on a 3002 daemon.
        assert!(reject_control_plane_on("http://localhost:3001", 3002).is_ok());
        assert!(reject_control_plane_on("http://localhost:3001", 3001).is_err());
    }

    #[test]
    fn control_plane_port_parsing_falls_back_to_default() {
        assert_eq!(parse_control_plane_port(None), 3001);
        assert_eq!(parse_control_plane_port(Some("3002")), 3002);
        assert_eq!(parse_control_plane_port(Some(" 3002 ")), 3002);
        assert_eq!(parse_control_plane_port(Some("junk")), 3001);
        assert_eq!(parse_control_plane_port(Some("0")), 3001);
    }

    #[test]
    fn guard_webview_url_blocks_file_and_non_http_schemes() {
        // file://, custom schemes, and bare javascript:/data: URIs can never be
        // driven into the webview — the one rail on the open path.
        for bad in [
            "file:///etc/passwd",
            "ftp://example.com/x",
            "javascript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "",
            "   ",
        ] {
            assert!(
                guard_webview_url(bad).is_err(),
                "{bad:?} must be refused on the webview path"
            );
        }
    }

    #[test]
    fn fetch_and_webview_guards_diverge_on_localhost() {
        // The whole point of the split: the SAME localhost dev-server URL is
        // REFUSED by the SSRF fetch guard but ALLOWED by the webview-open rail.
        assert!(guard_fetch_host("http://localhost:5173").is_err());
        assert!(guard_webview_url("http://localhost:5173").is_ok());
    }

    #[test]
    fn host_of_strips_scheme_userinfo_port_and_brackets() {
        assert_eq!(
            host_of("https://user:pw@Example.COM:8443/path?q"),
            "example.com"
        );
        assert_eq!(host_of("http://[2606:4700::1111]:80/x"), "2606:4700::1111");
    }

    #[test]
    fn append_capped_never_collects_more_than_the_byte_cap() {
        let mut body = vec![b'a'; READ_BYTE_CAP - 2];
        append_capped(&mut body, b"oversized chunk", READ_BYTE_CAP);
        assert_eq!(body.len(), READ_BYTE_CAP);
        append_capped(&mut body, b"ignored", READ_BYTE_CAP);
        assert_eq!(body.len(), READ_BYTE_CAP);
    }

    #[test]
    fn oversized_content_length_is_rejected_up_front() {
        assert!(validate_content_length(Some(READ_BYTE_CAP as u64), READ_BYTE_CAP).is_ok());
        assert!(validate_content_length(Some(READ_BYTE_CAP as u64 + 1), READ_BYTE_CAP).is_err());
        assert!(validate_content_length(None, READ_BYTE_CAP).is_ok());
    }

    #[test]
    fn validate_act_args_matches_the_action_contract() {
        assert!(validate_act_args("click", None).is_ok());
        assert!(validate_act_args("type", Some("hello")).is_ok());
        assert!(validate_act_args("type", Some("")).is_ok()); // clearing a field
        assert!(validate_act_args("type", None).is_err());
        assert!(validate_act_args("select", Some("Option A")).is_ok());
        assert!(validate_act_args("select", Some("")).is_err());
        assert!(validate_act_args("select", None).is_err());
        assert!(validate_act_args("submit", None).is_err());
    }

    #[test]
    fn format_snapshot_lists_refs_and_flags_status() {
        let snap = PageSnapshot {
            url: "https://example.com".into(),
            webview_id: Some("browser-1".into()),
            elements: vec![
                SnapshotElement {
                    ref_id: 0,
                    role: "link".into(),
                    name: "Home".into(),
                    tag: "a".into(),
                    value: None,
                    options: vec![],
                    options_truncated: false,
                    consequence: None,
                },
                SnapshotElement {
                    ref_id: 1,
                    role: "textbox".into(),
                    name: "Email".into(),
                    tag: "input".into(),
                    value: Some("me@x.com".into()),
                    options: vec![super::SnapshotOption {
                        label: "North \"quoted\"\nlocation".into(),
                        value: "551\nwest".into(),
                        label_truncated: false,
                        value_truncated: false,
                        disabled: true,
                        selected: true,
                    }],
                    options_truncated: true,
                    consequence: None,
                },
            ],
            truncated: false,
            status: "ok".into(),
            generation: "gen-a".into(),
        };
        let out = format_snapshot(&snap);
        assert!(out.contains("[0] link \"Home\""));
        assert!(out.contains("[1] textbox \"Email\" = \"me@x.com\""));
        assert!(out.contains("option label=\"North \\\"quoted\\\"\\nlocation\" value=\"551\\nwest\" [disabled] [selected]"));
        assert!(out.contains("more options omitted by snapshot limit"));
        assert!(out.contains("act_on_page once"));
        assert!(out.contains("click to toggle a checkbox"));
        assert!(out.contains("Verify all fields"));

        // A non-web page is reported, not listed.
        let refused = PageSnapshot {
            url: "file:///x".into(),
            webview_id: Some("browser-1".into()),
            elements: vec![],
            truncated: false,
            status: "refused_scheme".into(),
            generation: String::new(),
        };
        assert!(format_snapshot(&refused).contains("http(s)"));
    }

    #[test]
    fn bridge_calls_carry_the_daemon_token_when_there_is_one() {
        use super::{control_plane_url, with_bridge_token, NO_DAEMON_TOKEN};

        let client = reqwest::Client::new();
        let url = control_plane_url("/api/browser/act");
        let with = with_bridge_token(client.post(&url), Some("tok".to_string()))
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(
            with.headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok()),
            Some("Bearer tok")
        );
        // No token: refused here with its own message, never sent unauthenticated.
        let without = with_bridge_token(client.post(&url), None).err();
        assert_eq!(without.as_deref(), Some(NO_DAEMON_TOKEN));
    }
}
