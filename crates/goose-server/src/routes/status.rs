use axum::body::Body;
use axum::extract::State;
use axum::http::HeaderValue;
use axum::response::IntoResponse;
use axum::{extract::Path, http::StatusCode, routing::get, Json, Router};
use permagent::session::{generate_diagnostics, get_system_info, SystemInfo};
use std::sync::Arc;

use crate::state::AppState;

#[utoipa::path(get, path = "/status",
    responses(
        (status = 200, description = "ok", body = String),
    )
)]
async fn status() -> String {
    "ok".to_string()
}

#[utoipa::path(get, path = "/system_info",
    responses(
        (status = 200, description = "System information", body = SystemInfo),
    )
)]
async fn system_info() -> Json<SystemInfo> {
    Json(get_system_info())
}

#[utoipa::path(get, path = "/diagnostics/{session_id}",
    responses(
        (status = 200, description = "Diagnostics zip file", content_type = "application/zip", body = Vec<u8>),
        (status = 500, description = "Failed to generate diagnostics"),
    )
)]
async fn diagnostics(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
) -> impl IntoResponse {
    match generate_diagnostics(state.session_manager(), &session_id).await {
        Ok(zip_data) => {
            let filename = format!("attachment; filename=\"diagnostics_{}.zip\"", session_id);
            let headers = [
                (
                    http::header::CONTENT_TYPE,
                    HeaderValue::from_static("application/zip"),
                ),
                (
                    http::header::CONTENT_DISPOSITION,
                    HeaderValue::from_str(&filename).map_err(|_e| StatusCode::BAD_REQUEST)?,
                ),
            ];

            Ok((headers, Body::from(zip_data)))
        }
        Err(_) => Err(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

/// Every Tailscale call is bounded: a wedged CLI must read as "not running",
/// never hang the Devices panel.
const TAILSCALE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// Detection answers are cached briefly; the CLI costs 1-2 s per call.
const TAILNET_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(10);

const TAILSCALE_BINS: [&str; 2] = [
    "tailscale",
    "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
];

/// The one place a Tailscale process is built. `TAILSCALE_BE_CLI=1` makes the
/// macOS app binary behave as the CLI; without it, under the daemon's minimal
/// LaunchAgent environment, it tries to start the GUI and fails
/// ("CLIError error 3"), so the hub wrongly reports Tailscale as not running.
fn tailscale_command(bin: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new(bin);
    cmd.env("TAILSCALE_BE_CLI", "1");
    cmd
}

/// Async variant of [`tailscale_command`]; killed if the future is dropped.
fn tailscale_tokio_command(bin: &str) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::from(tailscale_command(bin));
    cmd.kill_on_drop(true);
    cmd
}

enum TailscaleRun {
    Done(std::process::Output),
    /// The binary does not exist / cannot be spawned.
    Missing,
    /// It started but did not answer within the bound.
    TimedOut,
}

async fn run_bounded(
    mut cmd: tokio::process::Command,
    timeout: std::time::Duration,
) -> TailscaleRun {
    cmd.stdin(std::process::Stdio::null());
    match tokio::time::timeout(timeout, cmd.output()).await {
        Ok(Ok(out)) => TailscaleRun::Done(out),
        Ok(Err(_)) => TailscaleRun::Missing,
        Err(_) => TailscaleRun::TimedOut,
    }
}

async fn run_tailscale(bin: &str, args: &[&str]) -> TailscaleRun {
    let mut cmd = tailscale_tokio_command(bin);
    cmd.args(args);
    run_bounded(cmd, TAILSCALE_TIMEOUT).await
}

type CachedJson = std::sync::Mutex<Option<(std::time::Instant, serde_json::Value)>>;
static STATUS_CACHE: CachedJson = std::sync::Mutex::new(None);
static ACCESS_CACHE: CachedJson = std::sync::Mutex::new(None);
/// Bumped whenever Serve is about to change, so a GET that started before the
/// change cannot re-cache its stale answer after the PUT wrote the fresh one.
static ACCESS_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn cache_get(cache: &CachedJson) -> Option<serde_json::Value> {
    let guard = cache.lock().ok()?;
    let (at, v) = guard.as_ref()?;
    (at.elapsed() < TAILNET_CACHE_TTL).then(|| v.clone())
}

fn cache_put(cache: &CachedJson, v: &serde_json::Value) {
    if let Ok(mut g) = cache.lock() {
        *g = Some((std::time::Instant::now(), v.clone()));
    }
}

/// The port this daemon is really bound to (set at startup), else `PORT`.
fn hub_port() -> u16 {
    std::env::var(permagent::agents::platform_extensions::browser::CONTROL_PLANE_PORT_ENV)
        .ok()
        .or_else(|| std::env::var("PORT").ok())
        .and_then(|p| p.trim().parse().ok())
        .unwrap_or(3001)
}

/// GET /api/tailnet/status — deterministic Tailscale detection for the
/// Devices pairing surface (MULTI_DEVICE.md). Tries the CLI in PATH, then the
/// macOS app bundle binary. Never errors: absence is a state, not a failure.
async fn tailnet_status() -> Json<serde_json::Value> {
    if let Some(v) = cache_get(&STATUS_CACHE) {
        return Json(v);
    }
    let v = detect_tailnet_status().await;
    cache_put(&STATUS_CACHE, &v);
    Json(v)
}

async fn detect_tailnet_status() -> serde_json::Value {
    for bin in TAILSCALE_BINS {
        if let Some(v) = status_from_run(run_tailscale(bin, &["status", "--json"]).await) {
            return v;
        }
    }
    serde_json::json!({
        "installed": false, "running": false,
        "magic_dns_name": null, "ips": [],
    })
}

/// Maps one `status --json` run to the response. None = binary missing, try
/// the next candidate. A timeout or a non-zero exit is "installed, not
/// running" (wedged or logged out), never a hang or an error.
fn status_from_run(run: TailscaleRun) -> Option<serde_json::Value> {
    match run {
        TailscaleRun::Missing => None,
        TailscaleRun::TimedOut => Some(not_running_status()),
        TailscaleRun::Done(out) if !out.status.success() => Some(not_running_status()),
        TailscaleRun::Done(out) => Some(parse_tailnet_status(&out.stdout)),
    }
}

fn not_running_status() -> serde_json::Value {
    serde_json::json!({
        "installed": true, "running": false,
        "magic_dns_name": null, "ips": [],
    })
}

fn parse_tailnet_status(stdout: &[u8]) -> serde_json::Value {
    let parsed: serde_json::Value = serde_json::from_slice(stdout).unwrap_or_default();
    let dns = parsed
        .pointer("/Self/DNSName")
        .and_then(|v| v.as_str())
        .map(|d| d.trim_end_matches('.').to_string());
    let ips = parsed
        .pointer("/Self/TailscaleIPs")
        .cloned()
        .unwrap_or_else(|| serde_json::json!([]));
    let running = parsed
        .pointer("/BackendState")
        .and_then(|v| v.as_str())
        .map(|st| st == "Running")
        .unwrap_or(false);
    serde_json::json!({
        "installed": true, "running": running,
        "magic_dns_name": dns, "ips": ips,
    })
}

/// GET /api/tailnet/access — is this hub reachable by your other devices?
///
/// Reports the state of `tailscale serve`, NOT a bind address. The daemon
/// deliberately stays on localhost: Tailscale's own security guidance is that a
/// backend listening on 0.0.0.0 (or even directly on the tailnet IP) can have
/// its identity headers spoofed by any peer that reaches it, so the backend
/// should be localhost-only and fronted by Serve. Serve also means nothing has
/// to change when the machine's tailnet IP changes — there is no address stored
/// anywhere to go stale.
///
/// `serve_url` is the EFFECTIVE state: any Serve mapping that proxies to this
/// hub's loopback port counts, including one set up outside the app.
async fn tailnet_access_get() -> Json<serde_json::Value> {
    if let Some(v) = cache_get(&ACCESS_CACHE) {
        return Json(v);
    }
    let generation = ACCESS_GEN.load(std::sync::atomic::Ordering::SeqCst);
    let bin = tailscale_bin().await;
    let serve = match &bin {
        Some(b) => read_serve_state(b).await,
        None => None,
    };
    let v = serde_json::json!({
        "enabled": serve.is_some(),
        "serve_url": serve,
        "available": bin.is_some(),
    });
    if ACCESS_GEN.load(std::sync::atomic::Ordering::SeqCst) == generation {
        cache_put(&ACCESS_CACHE, &v);
    }
    Json(v)
}

#[derive(serde::Deserialize)]
struct TailnetAccessRequest {
    enabled: bool,
}

/// PUT /api/tailnet/access — turn remote reachability on or off.
///
/// On: `tailscale serve --bg --http=80 <port>` publishes the loopback daemon to
/// the tailnet and nowhere else. Off: `tailscale serve --http=80 off`. Both are
/// idempotent and instant — no daemon restart, because the daemon's own bind
/// never changes.
async fn tailnet_access_put(
    Json(req): Json<TailnetAccessRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let bin = tailscale_bin().await.ok_or((
        StatusCode::PRECONDITION_FAILED,
        "Tailscale is not installed".to_string(),
    ))?;
    let port = hub_port().to_string();

    let args: Vec<&str> = if req.enabled {
        vec!["serve", "--bg", "--http=80", &port]
    } else {
        vec!["serve", "--http=80", "off"]
    };

    // State is about to change; never serve a stale cached answer after this.
    ACCESS_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    *ACCESS_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let out = match run_tailscale(&bin, &args).await {
        TailscaleRun::Done(out) => out,
        TailscaleRun::Missing => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not run tailscale".to_string(),
            ))
        }
        TailscaleRun::TimedOut => {
            return Err((
                StatusCode::GATEWAY_TIMEOUT,
                "tailscale serve timed out".to_string(),
            ))
        }
    };
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            if msg.is_empty() {
                "tailscale serve failed".into()
            } else {
                msg
            },
        ));
    }

    let serve = read_serve_state(&bin).await;
    let v = serde_json::json!({
        "enabled": serve.is_some(),
        "serve_url": serve,
        "available": true,
    });
    cache_put(&ACCESS_CACHE, &v);
    Ok(Json(v))
}

async fn tailscale_bin() -> Option<String> {
    for bin in TAILSCALE_BINS {
        if let TailscaleRun::Done(out) = run_tailscale(bin, &["version"]).await {
            if out.status.success() {
                return Some(bin.to_string());
            }
        }
    }
    None
}

/// The URL Serve is publishing THIS hub on, or None. Parsed from
/// `tailscale serve status --json` rather than the human output, which is
/// formatted for reading and changes between releases.
async fn read_serve_state(bin: &str) -> Option<String> {
    let TailscaleRun::Done(out) = run_tailscale(bin, &["serve", "status", "--json"]).await else {
        return None;
    };
    if !out.status.success() {
        return None;
    }
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    serve_url_from_json(&parsed, hub_port())
}

/// Is `target` (a Serve proxy destination such as `http://127.0.0.1:3001`) this
/// hub's loopback port?
fn proxy_targets_hub(target: &str, hub_port: u16) -> bool {
    let rest = target.split_once("://").map_or(target, |(_, r)| r);
    let authority = rest.split(['/', '?']).next().unwrap_or("");
    let Some((host, port)) = authority.rsplit_once(':') else {
        return false;
    };
    matches!(host, "127.0.0.1" | "localhost" | "[::1]") && port.parse() == Ok(hub_port)
}

/// Pure core of Serve detection (only the `/` handler counts: the pairing link
/// needs `/ui/` and `/pair/claim` at the root). `Web` keys are `host:port`; each maps to
/// `Handlers` of `{"/": {"Proxy": "http://127.0.0.1:3001"}}`. Only a mapping
/// whose proxy target is this hub's loopback port counts. Port 80 -> `http://host`,
/// 443 -> `https://host`, otherwise `http://host:port`; https is preferred when
/// several mappings qualify.
fn serve_url_from_json(parsed: &serde_json::Value, hub_port: u16) -> Option<String> {
    let web = parsed.get("Web")?.as_object()?;
    let mut urls: Vec<String> = Vec::new();
    for (key, cfg) in web {
        let Some((host, port)) = key.rsplit_once(':') else {
            continue;
        };
        let ours = cfg
            .get("Handlers")
            .and_then(|h| h.as_object())
            .is_some_and(|handlers| {
                handlers.get("/").into_iter().any(|h| {
                    h.get("Proxy")
                        .and_then(|p| p.as_str())
                        .is_some_and(|p| proxy_targets_hub(p, hub_port))
                })
            });
        if !ours {
            continue;
        }
        // The scheme comes from Serve's own TCP map; 443 defaults to https.
        let https = parsed
            .pointer(&format!("/TCP/{port}/HTTPS"))
            .and_then(|v| v.as_bool())
            .unwrap_or(port == "443");
        urls.push(match (https, port) {
            (true, "443") => format!("https://{host}"),
            (true, _) => format!("https://{host}:{port}"),
            (false, "80") => format!("http://{host}"),
            (false, _) => format!("http://{host}:{port}"),
        });
    }
    urls.sort_by_key(|u| !u.starts_with("https://"));
    urls.into_iter().next()
}

pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/status", get(status))
        .route("/system_info", get(system_info))
        // /api-prefixed alias (#381): the wizard's hardware scan calls the
        // modern /api surface (also what the vite dev proxy forwards).
        .route("/api/system_info", get(system_info))
        .route("/api/tailnet/status", get(tailnet_status))
        .with_state(state)
}

/// Bearer-protected: the diagnostics zip bundles daemon logs, config.yaml and
/// system info for an arbitrary session id — an exfiltration surface when
/// public (C2-class). Registered under the protected router in `routes::configure`.
pub fn protected_routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/diagnostics/{session_id}", get(diagnostics))
        // Changing Serve configuration controls who can reach the hub.
        .route(
            "/api/tailnet/access",
            get(tailnet_access_get).put(tailnet_access_put),
        )
        .with_state(state)
}

#[cfg(test)]
mod tailnet_tests {
    use super::*;

    const REAL_SERVE_JSON: &str = r#"{
      "TCP": {"3002": {"HTTP": true}, "80": {"HTTP": true}},
      "Web": {
        "my-mac.tail1234.ts.net:3002": {
          "Handlers": {"/": {"Proxy": "http://127.0.0.1:3002"}}
        },
        "my-mac.tail1234.ts.net:80": {
          "Handlers": {"/": {"Proxy": "http://127.0.0.1:3001"}}
        }
      }
    }"#;

    #[test]
    fn helper_sets_be_cli_env() {
        let cmd = tailscale_command("/usr/bin/env");
        let envs: Vec<_> = cmd.get_envs().collect();
        assert!(envs
            .iter()
            .any(|(k, v)| *k == "TAILSCALE_BE_CLI" && *v == Some(std::ffi::OsStr::new("1"))));
        let tcmd = tailscale_tokio_command("/usr/bin/env");
        let envs: Vec<_> = tcmd.as_std().get_envs().collect();
        assert!(envs
            .iter()
            .any(|(k, v)| *k == "TAILSCALE_BE_CLI" && *v == Some(std::ffi::OsStr::new("1"))));
    }

    #[tokio::test]
    async fn helper_env_reaches_the_child() {
        let TailscaleRun::Done(out) = run_tailscale("/usr/bin/env", &[]).await else {
            panic!("env should run");
        };
        assert!(String::from_utf8_lossy(&out.stdout).contains("TAILSCALE_BE_CLI=1"));
    }

    #[tokio::test]
    async fn timeout_is_reported_not_hung() {
        let mut cmd = tailscale_tokio_command("/bin/sleep");
        cmd.arg("30");
        let started = std::time::Instant::now();
        let r = run_bounded(cmd, std::time::Duration::from_millis(100)).await;
        assert!(matches!(r, TailscaleRun::TimedOut));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[tokio::test]
    async fn missing_binary_is_missing() {
        let r = run_tailscale("/nonexistent/tailscale-bin", &["version"]).await;
        assert!(matches!(r, TailscaleRun::Missing));
    }

    #[test]
    fn timeout_maps_to_not_running() {
        let v = status_from_run(TailscaleRun::TimedOut).expect("timeout is an answer");
        assert_eq!(v["installed"], true);
        assert_eq!(v["running"], false);
        assert!(v["magic_dns_name"].is_null());
        assert!(status_from_run(TailscaleRun::Missing).is_none());
    }

    #[test]
    fn status_parses_running_node() {
        let v = parse_tailnet_status(
            br#"{"BackendState":"Running","Self":{"DNSName":"my-mac.tail1234.ts.net.","TailscaleIPs":["100.1.2.3"]}}"#,
        );
        assert_eq!(v["running"], true);
        assert_eq!(v["magic_dns_name"], "my-mac.tail1234.ts.net");
    }

    #[test]
    fn serve_url_from_real_shape() {
        let parsed: serde_json::Value = serde_json::from_str(REAL_SERVE_JSON).unwrap();
        assert_eq!(
            serve_url_from_json(&parsed, 3001).as_deref(),
            Some("http://my-mac.tail1234.ts.net")
        );
    }

    #[test]
    fn serve_url_ignores_other_ports_and_targets() {
        let parsed: serde_json::Value = serde_json::from_str(REAL_SERVE_JSON).unwrap();
        // A hub on :3002 picks its own mapping, not the :80 one for :3001.
        assert_eq!(
            serve_url_from_json(&parsed, 3002).as_deref(),
            Some("http://my-mac.tail1234.ts.net:3002")
        );
        assert_eq!(serve_url_from_json(&parsed, 3003), None);
        let other: serde_json::Value = serde_json::from_str(
            r#"{"Web":{"h.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:8080"}}}}}"#,
        )
        .unwrap();
        assert_eq!(serve_url_from_json(&other, 3001), None);
        assert_eq!(serve_url_from_json(&serde_json::json!({}), 3001), None);
    }

    #[test]
    fn only_the_root_handler_counts() {
        let sub = serde_json::json!({
            "Web": {"h.ts.net:80": {"Handlers": {"/app": {"Proxy": "http://127.0.0.1:3001"}}}}
        });
        assert_eq!(serve_url_from_json(&sub, 3001), None);
        let both = serde_json::json!({
            "Web": {"h.ts.net:80": {"Handlers": {
                "/app": {"Proxy": "http://127.0.0.1:9"},
                "/": {"Proxy": "http://127.0.0.1:3001"}
            }}}
        });
        assert_eq!(
            serve_url_from_json(&both, 3001).as_deref(),
            Some("http://h.ts.net")
        );
    }

    #[test]
    fn serve_url_port_forms() {
        let j = |key: &str| serde_json::json!({"Web": {key: {"Handlers": {"/": {"Proxy": "http://127.0.0.1:3001"}}}}});
        assert_eq!(
            serve_url_from_json(&j("h.ts.net:443"), 3001).as_deref(),
            Some("https://h.ts.net")
        );
        // No TCP entry for a non-default port: plain http.
        assert_eq!(
            serve_url_from_json(&j("h.ts.net:8443"), 3001).as_deref(),
            Some("http://h.ts.net:8443")
        );
        // Serve's TCP map says that port speaks TLS.
        let tls = serde_json::json!({
            "TCP": {"8443": {"HTTPS": true}},
            "Web": {"h.ts.net:8443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:3001"}}}}
        });
        assert_eq!(
            serve_url_from_json(&tls, 3001).as_deref(),
            Some("https://h.ts.net:8443")
        );
        assert_eq!(
            serve_url_from_json(&j("h.ts.net:80"), 3001).as_deref(),
            Some("http://h.ts.net")
        );
    }

    #[test]
    fn proxy_target_matching() {
        assert!(proxy_targets_hub("http://127.0.0.1:3001", 3001));
        assert!(proxy_targets_hub("http://localhost:3001/", 3001));
        assert!(proxy_targets_hub("127.0.0.1:3001", 3001));
        assert!(!proxy_targets_hub("http://127.0.0.1:30011", 3001));
        assert!(!proxy_targets_hub("http://10.0.0.5:3001", 3001));
    }
}
