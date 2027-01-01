//! Loopback-only guard for routes that must never be reachable off-box (#630),
//! plus a local bridge credential (2026-11-06).
//!
//! The browser bridge (`/api/browser/navigate` + `/api/browser/content/*` +
//! `/api/browser/{snapshot,act}/*`) and `/api/desktop/*` are not on the bearer
//! rail: they're driven by the in-process agent tools, which hold no daemon
//! token, and fulfilled by the desktop webview. An unauthenticated `navigate`
//! lets a remote peer drive the user's browser, and `content/read` lets it
//! exfiltrate the current tab, so these routes reject any non-loopback peer.
//!
//! 2026-11-06 (QA flow-tests, Area 6 S1 / SUMMARY P0 #1): loopback alone is
//! NOT enough. Remote access is `tailscale serve`, a local reverse proxy, so
//! every tailnet request arrives from 127.0.0.1. Forwarding headers
//! (`X-Forwarded-For`, `Tailscale-User-Login`, …) are not trusted either way —
//! they are caller-controlled and their absence proves nothing. Instead a
//! loopback request must ALSO present one of:
//! - the local bridge credential in `x-permagent-bridge-token`
//!   (`permagent::security::bridge_credential`, minted per daemon start), sent
//!   by the agent tools; or
//! - the MASTER daemon token as `Authorization: Bearer`, sent by the hub's own
//!   desktop app when it fulfils a pending bridge request. Per-device (phone)
//!   tokens are deliberately not accepted: a paired device reaches these
//!   effects through the authenticated agent, not directly.
//!
//! It reads the peer via `ConnectInfo<SocketAddr>`, so the server MUST be served
//! with `into_make_service_with_connect_info::<SocketAddr>()` — if the peer
//! address is absent the extractor rejects and the guard fails closed (denies),
//! which is the safe default for a security control. A daemon that never
//! installed a bridge credential likewise refuses bridge-token callers.
//!
//! The app line added a second, independent layer on top:
//! [`require_bridge_credential`] also refuses anything carrying proxy headers
//! (`X-Forwarded-For`, `Tailscale-*`, `X-Secret-Key`, ...) or a non-loopback
//! `Host`, so a tailnet peer or tunnel client is refused even if it somehow
//! held a credential. The routes stack both: loopback peer + credential
//! (outermost, so it answers first), then no proxy headers + loopback Host +
//! credential. Status codes through the stack: no or wrong credential is 401
//! (also when no credential is installed at all); a proxied, tailnet-Host or
//! Host-less request WITH a credential is 403; a non-loopback peer is 403. The credential is the bridge
//! token OR the master daemon token, never a device token.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, StatusCode},
    middleware::Next,
    response::Response,
};

use permagent::security::bridge_credential;

/// What a bridge request is checked against. Snapshotted when the routes are
/// built (the daemon installs the bridge credential before that).
#[derive(Clone, Default)]
pub struct BridgeAuth {
    bridge_token: Option<Arc<str>>,
    master_token: Option<Arc<str>>,
}

impl BridgeAuth {
    pub fn new(bridge_token: Option<&str>, master_token: Option<&str>) -> Self {
        Self {
            bridge_token: bridge_token.map(Arc::from),
            master_token: master_token.map(Arc::from),
        }
    }

    pub fn from_app(state: &crate::state::AppState) -> Self {
        Self::new(bridge_credential::expected(), state.daemon_token.as_deref())
    }
}

fn ct_matches(expected: Option<&str>, provided: Option<&str>) -> bool {
    match (expected, provided) {
        (Some(e), Some(p)) if !e.is_empty() => {
            bool::from(subtle::ConstantTimeEq::ct_eq(p.as_bytes(), e.as_bytes()))
        }
        _ => false,
    }
}

/// Pure decision: loopback peer AND (bridge credential OR master token).
/// Both compares always run, so timing does not reveal which one matched.
pub fn authorize(
    peer: SocketAddr,
    headers: &HeaderMap,
    auth: &BridgeAuth,
) -> Result<(), StatusCode> {
    if !peer.ip().is_loopback() {
        return Err(StatusCode::FORBIDDEN);
    }
    let bridge = headers
        .get(bridge_credential::HEADER)
        .and_then(|v| v.to_str().ok());
    let bridge_ok = ct_matches(auth.bridge_token.as_deref(), bridge);
    let master_ok = ct_matches(
        auth.master_token.as_deref(),
        crate::middleware::auth::bearer_token(headers),
    );
    if bridge_ok | master_ok {
        Ok(())
    } else {
        Err(StatusCode::UNAUTHORIZED)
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

/// Bridge or master credential, without the peer check. Pure, so it is
/// testable without an `AppState`. Both compares always run. When this install
/// has neither credential at all the answer is a 503 here. Through the routes'
/// real stack that branch is unreachable: the outer [`require_loopback`] runs
/// first and answers 401 for the same install, so production returns 401.
fn check_credential(headers: &HeaderMap, auth: &BridgeAuth) -> Result<(), StatusCode> {
    let none_installed = auth.bridge_token.as_deref().is_none_or(str::is_empty)
        && auth.master_token.as_deref().is_none_or(str::is_empty);
    if none_installed {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let bridge = headers
        .get(bridge_credential::HEADER)
        .and_then(|v| v.to_str().ok());
    let bridge_ok = ct_matches(auth.bridge_token.as_deref(), bridge);
    let master_ok = ct_matches(
        auth.master_token.as_deref(),
        crate::middleware::auth::bearer_token(headers),
    );
    if bridge_ok | master_ok {
        Ok(())
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

/// The same-box bridge decision. `authority` is the URI authority, used only
/// when there is no `Host` header. Fails closed: proxied requests and a
/// missing or non-loopback `Host` are refused before the credential is looked
/// at. Only the bridge token or the master token is accepted: a paired device
/// reaches these features through the agent, never by driving the desktop's
/// browser or launching apps itself.
pub fn check_bridge_request(
    headers: &HeaderMap,
    authority: Option<&str>,
    auth: &BridgeAuth,
) -> Result<(), (StatusCode, &'static str)> {
    check_direct_local_request(headers, authority)?;
    check_credential(headers, auth)
        .map_err(|status| (status, "the bridge or daemon token is missing or wrong"))
}

/// Reject reverse-proxied requests even when the proxy itself connects on loopback.
pub(crate) fn check_direct_local_request(
    headers: &HeaderMap,
    authority: Option<&str>,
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
        return Err((StatusCode::FORBIDDEN, "the Host is not a loopback address"));
    }
    Ok(())
}

/// Whether a request comes straight from this machine: a loopback peer, a
/// loopback `Host` and no proxy headers. No peer address counts as no.
pub(crate) fn is_direct_local_request(request: &Request) -> bool {
    request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|peer| peer.0.ip().is_loopback())
        && check_direct_local_request(
            request.headers(),
            request.uri().authority().map(|a| a.as_str()),
        )
        .is_ok()
}

async fn guard_bridge(
    auth: &BridgeAuth,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let authority = request.uri().authority().map(|a| a.as_str().to_owned());
    if let Err((status, reason)) =
        check_bridge_request(request.headers(), authority.as_deref(), auth)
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

/// Second guard on the browser and desktop bridges, alongside
/// [`require_loopback`]: refuses proxied requests and a non-loopback `Host`,
/// and requires the bridge or master credential.
pub async fn require_bridge_credential(
    State(auth): State<BridgeAuth>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    guard_bridge(&auth, request, next).await
}

pub async fn require_loopback(
    State(auth): State<BridgeAuth>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    match authorize(peer, request.headers(), &auth) {
        Ok(()) => Ok(next.run(request).await),
        Err(status) => {
            tracing::warn!(
                target: "permagentd::browser",
                %peer,
                path = %request.uri().path(),
                status = status.as_u16(),
                "rejected request to the loopback-only bridge (off-box peer or missing bridge credential)"
            );
            Err(status)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request as HttpRequest, routing::get, Router};
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use tower::ServiceExt;

    const BRIDGE: &str = "bridge-secret";
    const MASTER: &str = "master-secret";

    fn app() -> Router {
        Router::new().route("/x", get(|| async { "ok" })).layer(
            axum::middleware::from_fn_with_state(
                BridgeAuth::new(Some(BRIDGE), Some(MASTER)),
                require_loopback,
            ),
        )
    }

    async fn status_with(ip: IpAddr, headers: &[(&str, &str)]) -> StatusCode {
        // Mirror how axum's ConnectInfo make-service supplies the peer: the
        // extractor reads `ConnectInfo<SocketAddr>` from request extensions.
        let mut b = HttpRequest::builder()
            .uri("/x")
            .extension(ConnectInfo(SocketAddr::new(ip, 40000)));
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        app()
            .oneshot(b.body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    }

    const LO4: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

    #[tokio::test]
    async fn loopback_with_bridge_credential_passes() {
        let h = [(bridge_credential::HEADER, BRIDGE)];
        assert_eq!(status_with(LO4, &h).await, StatusCode::OK);
        assert_eq!(
            status_with(IpAddr::V6(Ipv6Addr::LOCALHOST), &h).await,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn loopback_with_master_bearer_passes() {
        let bearer = format!("Bearer {MASTER}");
        assert_eq!(
            status_with(LO4, &[("authorization", bearer.as_str())]).await,
            StatusCode::OK
        );
    }

    /// The QA S1 case: `tailscale serve` delivers tailnet requests from
    /// 127.0.0.1 with no credential. Loopback alone must no longer pass.
    #[tokio::test]
    async fn loopback_without_credential_is_refused() {
        assert_eq!(status_with(LO4, &[]).await, StatusCode::UNAUTHORIZED);
        // Forwarding / tailscale identity headers neither admit nor matter.
        assert_eq!(
            status_with(
                LO4,
                &[
                    ("x-forwarded-for", "127.0.0.1"),
                    ("tailscale-user-login", "me@example.com"),
                ]
            )
            .await,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn wrong_credentials_are_refused() {
        assert_eq!(
            status_with(LO4, &[(bridge_credential::HEADER, "nope")]).await,
            StatusCode::UNAUTHORIZED
        );
        // The bridge token is not a bearer token, and vice versa.
        let bearer = format!("Bearer {BRIDGE}");
        assert_eq!(
            status_with(LO4, &[("authorization", bearer.as_str())]).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            status_with(LO4, &[(bridge_credential::HEADER, MASTER)]).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            status_with(LO4, &[(bridge_credential::HEADER, "")]).await,
            StatusCode::UNAUTHORIZED
        );
    }

    #[test]
    fn uninstalled_credentials_fail_closed() {
        let peer = SocketAddr::new(LO4, 1);
        let mut h = HeaderMap::new();
        h.insert(bridge_credential::HEADER, "".parse().unwrap());
        h.insert("authorization", "Bearer ".parse().unwrap());
        assert_eq!(
            authorize(peer, &h, &BridgeAuth::default()),
            Err(StatusCode::UNAUTHORIZED)
        );
        assert_eq!(
            authorize(peer, &h, &BridgeAuth::new(Some(""), Some(""))),
            Err(StatusCode::UNAUTHORIZED)
        );
    }

    #[tokio::test]
    async fn off_box_peers_are_forbidden_even_with_credential() {
        let h = [(bridge_credential::HEADER, BRIDGE)];
        assert_eq!(
            status_with(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)), &h).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            status_with(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 4)), &h).await,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn missing_peer_fails_closed() {
        // No ConnectInfo extension at all → the extractor rejects → the guard
        // denies rather than serving the bridge unguarded.
        let request = HttpRequest::builder()
            .uri("/x")
            .header(bridge_credential::HEADER, BRIDGE)
            .body(Body::empty())
            .unwrap();
        let status = app().oneshot(request).await.unwrap().status();
        assert_ne!(status, StatusCode::OK);
    }

    // ---- second layer: proxy headers, Host, credential (app line) ----

    fn bridge_layer_app() -> Router {
        let auth = BridgeAuth::new(Some(BRIDGE), Some(MASTER));
        Router::new()
            .route("/api/browser/act", get(|| async { "acted" }))
            .layer(axum::middleware::from_fn_with_state(
                auth.clone(),
                require_bridge_credential,
            ))
            .layer(axum::middleware::from_fn_with_state(auth, require_loopback))
    }

    /// Status for a request from a loopback peer through the routes' real
    /// two-layer stack (`require_loopback` outermost, then
    /// `require_bridge_credential`), as `browser_content`, `browser_act` and
    /// `desktop_control` mount it. Only the peer is fixed; headers vary.
    async fn bridge_status(auth_installed: bool, headers: &[(&str, &str)]) -> StatusCode {
        let auth = if auth_installed {
            BridgeAuth::new(Some(BRIDGE), Some(MASTER))
        } else {
            BridgeAuth::default()
        };
        let app = Router::new()
            .route("/api/browser/act", get(|| async { "acted" }))
            .layer(axum::middleware::from_fn_with_state(
                auth.clone(),
                require_bridge_credential,
            ))
            .layer(axum::middleware::from_fn_with_state(auth, require_loopback));
        let mut builder = HttpRequest::builder()
            .uri("/api/browser/act")
            .extension(ConnectInfo(SocketAddr::new(LO4, 40000)));
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        app.oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    }

    #[tokio::test]
    async fn stacked_guards_pass_direct_loopback_with_either_credential() {
        let bearer = format!("Bearer {MASTER}");
        for host in ["127.0.0.1:3001", "localhost:3001", "[::1]:3001"] {
            for cred in [
                ("authorization", bearer.as_str()),
                (bridge_credential::HEADER, BRIDGE),
            ] {
                let peer = SocketAddr::new(LO4, 40000);
                let req = HttpRequest::builder()
                    .uri("/api/browser/act")
                    .extension(ConnectInfo(peer))
                    .header("host", host)
                    .header(cred.0, cred.1)
                    .body(Body::empty())
                    .unwrap();
                let status = bridge_layer_app().oneshot(req).await.unwrap().status();
                assert_eq!(status, StatusCode::OK, "{host} {cred:?}");
            }
        }
    }

    #[tokio::test]
    async fn a_missing_or_wrong_credential_is_refused_with_401() {
        let host = ("host", "127.0.0.1:3001");
        assert_eq!(bridge_status(true, &[host]).await, StatusCode::UNAUTHORIZED);
        assert_eq!(
            bridge_status(true, &[host, ("authorization", "Bearer device-token")]).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            bridge_status(true, &[host, (bridge_credential::HEADER, "wrong")]).await,
            StatusCode::UNAUTHORIZED
        );
        // A daemon with no credential installed refuses with 401, never 503:
        // the outer `require_loopback` answers first, so the inner guard's 503
        // (see `an_install_with_no_credential_is_a_503_at_the_inner_guard`) is
        // not reachable through the routes. Fail closed either way.
        let bearer = format!("Bearer {MASTER}");
        assert_eq!(
            bridge_status(false, &[host, ("authorization", bearer.as_str())]).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            bridge_status(false, &[host, (bridge_credential::HEADER, BRIDGE)]).await,
            StatusCode::UNAUTHORIZED
        );
    }

    /// The inner guard alone, which is all the 503 branch lives in.
    #[test]
    fn an_install_with_no_credential_is_a_503_at_the_inner_guard() {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", format!("Bearer {MASTER}").parse().unwrap());
        assert_eq!(
            check_credential(&headers, &BridgeAuth::default()),
            Err(StatusCode::SERVICE_UNAVAILABLE)
        );
    }

    #[tokio::test]
    async fn a_proxied_request_is_refused_through_the_real_stack() {
        let bearer = format!("Bearer {MASTER}");
        let auth = ("authorization", bearer.as_str());
        let bridge = (bridge_credential::HEADER, BRIDGE);
        let host = ("host", "127.0.0.1:3001");
        for proxy_header in [
            ("x-forwarded-for", "100.101.102.103"),
            ("forwarded", "for=100.101.102.103"),
            ("tailscale-user-login", "someone@example.com"),
            ("via", "1.1 proxy"),
            ("x-secret-key", "tunnel-secret"),
        ] {
            // With a credential the outer layer lets it through and the inner
            // guard refuses the proxy: 403.
            assert_eq!(
                bridge_status(true, &[host, auth, proxy_header]).await,
                StatusCode::FORBIDDEN,
                "{proxy_header:?}"
            );
            assert_eq!(
                bridge_status(true, &[host, bridge, proxy_header]).await,
                StatusCode::FORBIDDEN,
                "{proxy_header:?} with bridge token"
            );
            // Without one the outer layer refuses first: 401, not 403.
            assert_eq!(
                bridge_status(true, &[host, proxy_header]).await,
                StatusCode::UNAUTHORIZED,
                "{proxy_header:?} with no credential"
            );
        }
    }

    #[tokio::test]
    async fn a_tailnet_or_missing_host_is_refused_through_the_real_stack() {
        let bearer = format!("Bearer {MASTER}");
        let auth = ("authorization", bearer.as_str());
        let bridge = (bridge_credential::HEADER, BRIDGE);
        // `tailscale serve` keeps the tailnet name as the Host.
        for cred in [auth, bridge] {
            assert_eq!(
                bridge_status(true, &[("host", "mac.tail1234.ts.net"), cred]).await,
                StatusCode::FORBIDDEN,
                "tailnet Host with {cred:?}"
            );
            assert_eq!(
                bridge_status(true, &[cred]).await,
                StatusCode::FORBIDDEN,
                "no Host at all fails closed with {cred:?}"
            );
        }
        // And a non-loopback peer never reaches the inner guard.
        let app = bridge_layer_app();
        let req = HttpRequest::builder()
            .uri("/api/browser/act")
            .extension(ConnectInfo(SocketAddr::new(
                "100.64.0.9".parse().unwrap(),
                40000,
            )))
            .header("host", "127.0.0.1:3001")
            .header(bridge_credential::HEADER, BRIDGE)
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.oneshot(req).await.unwrap().status(),
            StatusCode::FORBIDDEN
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
