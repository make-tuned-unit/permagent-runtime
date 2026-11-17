//! Loopback-only guard for routes that must never be reachable off-box (#630).
//!
//! The browser bridge (`/api/browser/navigate` + `/api/browser/content/*`) is
//! unauthenticated by design: it's driven by the in-process MCP tool, which has
//! no daemon token. That is safe while the daemon binds `127.0.0.1` — every peer
//! is loopback. But the multi-device / tailnet story binds a *routable* address,
//! and at that point an unauthenticated `navigate` lets a remote peer drive the
//! user's browser, and `content/read` lets it exfiltrate the current tab. This
//! guard closes that surface without token plumbing: it rejects any request
//! whose peer is not a loopback address, so the bridge stays strictly local
//! regardless of bind host.
//!
//! In-process and same-box webview callers (`127.0.0.1` / `::1`) pass; network
//! peers get `403`. It reads the peer via `ConnectInfo<SocketAddr>`, so the
//! server MUST be served with `into_make_service_with_connect_info::<SocketAddr>()`
//! — if the peer address is absent the extractor rejects and the guard fails
//! closed (denies), which is the safe default for a security control.
//!
//! A loopback peer is not enough on its own, though. Remote access runs
//! `tailscale serve`, and a started tunnel forwards too: both connect to the
//! daemon FROM localhost, so a tailnet peer or a tunnel client arrives as
//! `127.0.0.1`. [`require_bridge_credential`] therefore also refuses anything
//! carrying proxy headers or a non-loopback `Host`, and requires the master
//! daemon token, which both legitimate callers hold: the in-process agent
//! tools (they read it from `secrets/daemon_token.json`) and the desktop
//! webview (it gets it over IPC and sends it on every request).

use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, StatusCode},
    middleware::Next,
    response::Response,
};

use crate::state::AppState;

pub async fn require_loopback(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    if peer.ip().is_loopback() {
        Ok(next.run(request).await)
    } else {
        tracing::warn!(
            target: "permagentd::browser",
            %peer,
            path = %request.uri().path(),
            "rejected non-loopback request to the loopback-only browser bridge"
        );
        Err(StatusCode::FORBIDDEN)
    }
}

/// Headers a reverse proxy or tunnel adds. Their presence means the request
/// did not originate on this machine, whatever the peer address says. Lower
/// case, as `HeaderMap` stores names; every `tailscale-` header counts too.
const PROXY_HEADERS: &[&str] = &[
    "forwarded",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
    "x-forwarded-port",
    "x-real-ip",
    "via",
    "cf-connecting-ip",
    "true-client-ip",
    // The lapstone tunnel copies the remote client's headers and then always
    // adds its own `X-Secret-Key`; no same-box caller sends it.
    "x-secret-key",
];

/// `localhost`, `127.0.0.0/8` or `[::1]`, with or without a port.
fn is_loopback_host(host: &str) -> bool {
    let host = host.trim();
    if let Some(rest) = host.strip_prefix('[') {
        let ip = rest.split_once(']').map(|(ip, _)| ip).unwrap_or_default();
        return ip
            .parse::<std::net::Ipv6Addr>()
            .is_ok_and(|ip| ip.is_loopback());
    }
    let name = host.split(':').next().unwrap_or(host);
    name.eq_ignore_ascii_case("localhost")
        || name
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// The same-box bridge decision, pure so it is testable without an
/// `AppState`. `authority` is the URI authority, used only when there is no
/// `Host` header. Fails closed: no `Host` at all is refused, and no daemon
/// token on this install is a 503 (see `auth::validate_token_value`). Only the
/// master token is accepted: a paired device reaches these features through
/// the agent, never by driving the desktop's browser or launching apps itself.
pub fn check_bridge_request(
    headers: &HeaderMap,
    authority: Option<&str>,
    expected_token: Option<&str>,
) -> Result<(), (StatusCode, &'static str)> {
    if headers.keys().any(|name| {
        let name = name.as_str();
        PROXY_HEADERS.contains(&name) || name.starts_with("tailscale-")
    }) {
        return Err((
            StatusCode::FORBIDDEN,
            "the request came through a proxy or tunnel",
        ));
    }
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .or(authority);
    if !host.is_some_and(is_loopback_host) {
        return Err((
            StatusCode::FORBIDDEN,
            "the Host is not a loopback address",
        ));
    }
    crate::middleware::auth::validate_token_value(
        expected_token,
        crate::middleware::auth::bearer_token(headers),
    )
    .map_err(|status| (status, "the daemon token is missing or wrong"))
}

async fn guard_bridge(
    expected_token: Option<&str>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let authority = request.uri().authority().map(|a| a.as_str().to_owned());
    if let Err((status, reason)) =
        check_bridge_request(request.headers(), authority.as_deref(), expected_token)
    {
        tracing::warn!(
            target: "permagentd::browser",
            path = %request.uri().path(),
            %status,
            "refused a request to a same-box bridge: {reason}"
        );
        return Err(status);
    }
    Ok(next.run(request).await)
}

/// Second guard on the browser and desktop bridges, inside
/// [`require_loopback`]: refuses proxied requests and requires the master
/// daemon token (see the module docs for why a loopback peer is not enough).
pub async fn require_bridge_credential(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    guard_bridge(state.daemon_token.as_deref(), request, next).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request as HttpRequest, routing::get, Router};
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use tower::ServiceExt;

    fn app() -> Router {
        Router::new()
            .route("/x", get(|| async { "ok" }))
            .layer(axum::middleware::from_fn(require_loopback))
    }

    async fn status_for(ip: IpAddr) -> StatusCode {
        // Mirror how axum's ConnectInfo make-service supplies the peer: the
        // extractor reads `ConnectInfo<SocketAddr>` from request extensions.
        let request = HttpRequest::builder()
            .uri("/x")
            .extension(ConnectInfo(SocketAddr::new(ip, 40000)))
            .body(Body::empty())
            .unwrap();
        app().oneshot(request).await.unwrap().status()
    }

    #[tokio::test]
    async fn loopback_peers_pass() {
        assert_eq!(
            status_for(IpAddr::V4(Ipv4Addr::LOCALHOST)).await,
            StatusCode::OK
        );
        assert_eq!(
            status_for(IpAddr::V6(Ipv6Addr::LOCALHOST)).await,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn off_box_peers_are_forbidden() {
        assert_eq!(
            status_for(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5))).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            status_for(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 4))).await,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn missing_peer_fails_closed() {
        // No ConnectInfo extension at all → the extractor rejects → the guard
        // denies rather than serving the bridge unguarded.
        let request = HttpRequest::builder()
            .uri("/x")
            .body(Body::empty())
            .unwrap();
        let status = app().oneshot(request).await.unwrap().status();
        assert_ne!(status, StatusCode::OK);
    }

    const TOKEN: &str = "daemon-token-for-tests";

    async fn test_bridge_guard(
        State(token): State<Option<String>>,
        request: Request,
        next: Next,
    ) -> Result<Response, StatusCode> {
        guard_bridge(token.as_deref(), request, next).await
    }

    /// The bridges' real stack: the credential guard inside the loopback guard.
    fn bridge_app(daemon_token: Option<&str>) -> Router {
        Router::new()
            .route("/api/browser/act", get(|| async { "acted" }))
            .layer(axum::middleware::from_fn_with_state(
                daemon_token.map(str::to_string),
                test_bridge_guard,
            ))
            .layer(axum::middleware::from_fn(require_loopback))
    }

    async fn bridge_status(daemon_token: Option<&str>, headers: &[(&str, &str)]) -> StatusCode {
        let peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 40000);
        let mut builder = HttpRequest::builder()
            .uri("/api/browser/act")
            .extension(ConnectInfo(peer));
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let request = builder.body(Body::empty()).unwrap();
        bridge_app(daemon_token)
            .oneshot(request)
            .await
            .unwrap()
            .status()
    }

    #[tokio::test]
    async fn a_direct_loopback_call_with_the_daemon_token_passes() {
        let bearer = format!("Bearer {TOKEN}");
        for host in ["127.0.0.1:3001", "localhost:3001", "[::1]:3001"] {
            let auth = ("authorization", bearer.as_str());
            let status = bridge_status(Some(TOKEN), &[("host", host), auth]).await;
            assert_eq!(status, StatusCode::OK, "{host}");
        }
    }

    #[tokio::test]
    async fn a_missing_or_wrong_credential_is_refused() {
        let host = ("host", "127.0.0.1:3001");
        assert_eq!(
            bridge_status(Some(TOKEN), &[host]).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            bridge_status(Some(TOKEN), &[host, ("authorization", "Bearer device-token")]).await,
            StatusCode::UNAUTHORIZED
        );
        // An install with no daemon token refuses rather than opening up.
        let bearer = format!("Bearer {TOKEN}");
        assert_eq!(
            bridge_status(None, &[host, ("authorization", bearer.as_str())]).await,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[tokio::test]
    async fn a_proxied_request_is_refused_even_with_the_daemon_token() {
        let bearer = format!("Bearer {TOKEN}");
        let auth = ("authorization", bearer.as_str());
        let host = ("host", "127.0.0.1:3001");
        for proxy_header in [
            ("x-forwarded-for", "100.101.102.103"),
            ("forwarded", "for=100.101.102.103"),
            ("tailscale-user-login", "someone@example.com"),
            ("via", "1.1 proxy"),
            ("x-secret-key", "tunnel-secret"),
        ] {
            assert_eq!(
                bridge_status(Some(TOKEN), &[host, auth, proxy_header]).await,
                StatusCode::FORBIDDEN,
                "{proxy_header:?}"
            );
        }
        // `tailscale serve` keeps the tailnet name as the Host.
        assert_eq!(
            bridge_status(Some(TOKEN), &[("host", "mac.tail1234.ts.net"), auth]).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            bridge_status(Some(TOKEN), &[auth]).await,
            StatusCode::FORBIDDEN,
            "no Host at all fails closed"
        );
    }

    #[test]
    fn loopback_host_parsing() {
        for host in [
            "localhost",
            "LOCALHOST:80",
            "127.0.0.1",
            "127.3.4.5:3001",
            "[::1]:1",
        ] {
            assert!(is_loopback_host(host), "{host}");
        }
        for host in [
            "mac.tail1234.ts.net",
            "100.101.102.103:80",
            "localhost.evil.com",
            "[::2]:1",
            "",
        ] {
            assert!(!is_loopback_host(host), "{host}");
        }
    }
}
