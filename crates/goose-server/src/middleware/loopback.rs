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
}
