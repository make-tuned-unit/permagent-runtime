use crate::state::AppState;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::post,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

/// Shared bridge for pending browser round-trip requests.
///
/// Each request gets its own UUID-keyed oneshot channel, so concurrent calls are
/// fully independent — they don't share a slot or interfere with each other's
/// timeouts. Generic over the payload `T` so the read path (`PageContent`) and
/// the act-on-page paths (snapshot / act results, see `browser_act.rs`) reuse the
/// same correlation machinery.
pub struct PendingBridge<T> {
    pending: Mutex<HashMap<String, oneshot::Sender<T>>>,
}

impl<T> Default for PendingBridge<T> {
    fn default() -> Self {
        Self {
            pending: Mutex::new(HashMap::new()),
        }
    }
}

/// RAII handle for one pending request. Dropping it releases the slot.
///
/// The slot used to be reclaimed ONLY by `fulfill` or the route's explicit
/// timeout `cancel`. Neither runs when the caller goes away early — the MCP
/// request dropped because the turn was aborted — so the entry sat in the map
/// forever and the bridge grew without bound across a long session. Tying the
/// slot's lifetime to a guard makes every exit path, including the ones nobody
/// wrote code for, release it.
pub struct PendingSlot<T> {
    id: String,
    bridge: Arc<PendingBridge<T>>,
}

impl<T> PendingSlot<T> {
    /// The request id to put on the wire for the frontend to answer with.
    pub fn id(&self) -> &str {
        &self.id
    }
}

impl<T> Drop for PendingSlot<T> {
    fn drop(&mut self) {
        // A poisoned lock means another thread panicked mid-map-op; recover the
        // guard rather than panicking again inside a drop.
        let mut pending = match self.bridge.pending.lock() {
            Ok(p) => p,
            Err(poisoned) => poisoned.into_inner(),
        };
        pending.remove(&self.id);
    }
}

impl<T> PendingBridge<T> {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, oneshot::Sender<T>>> {
        match self.pending.lock() {
            Ok(p) => p,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Register a pending request; returns the slot guard (hold it for as long
    /// as the request is live) and the receiver to await.
    pub fn request(self: &Arc<Self>) -> (PendingSlot<T>, oneshot::Receiver<T>) {
        let id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        self.lock().insert(id.clone(), tx);
        (
            PendingSlot {
                id,
                bridge: Arc::clone(self),
            },
            rx,
        )
    }

    /// Deliver a result to the awaiting request. Returns false when the id is
    /// unknown (already fulfilled, or the requester went away).
    pub fn fulfill(&self, request_id: &str, value: T) -> bool {
        if let Some(tx) = self.lock().remove(request_id) {
            tx.send(value).is_ok()
        } else {
            false
        }
    }

    /// Whether a request is still live. Browser clients check this immediately
    /// before starting a delayed native-webview side effect; buffered/replayed
    /// events must not create a tab after their route has timed out.
    pub fn is_pending(&self, request_id: &str) -> bool {
        self.lock().contains_key(request_id)
    }

    /// How many requests are currently outstanding — the leak signal. Test-only
    /// for now: nothing in production reads it, and shipping unused API surface
    /// is how a dead-code warning becomes a red lint.
    #[cfg(test)]
    pub fn pending_count(&self) -> usize {
        self.lock().len()
    }
}

/// The read-page bridge (#612): correlates `read_browser_content` round-trips.
pub type BrowserContentBridge = PendingBridge<PageContent>;

/// The UI acknowledges an agent navigation only after the new webview has
/// become the active tab. This keeps the following read request from racing
/// the asynchronous browser-tab creation path.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserNavigationResult {
    pub ok: bool,
    /// True only when the UI observed a main-frame commit from this request's
    /// newly started navigation. This distinguishes a real redirect from a
    /// stale finished page that happens to be active in the same webview.
    #[serde(default)]
    pub navigation_started: bool,
    #[serde(default)]
    pub requested_url: Option<String>,
    #[serde(default)]
    pub webview_id: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub navigation_generation: Option<u64>,
    #[serde(default)]
    pub error: Option<String>,
}

pub type BrowserNavigationBridge = PendingBridge<BrowserNavigationResult>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserReadExpectation {
    pub webview_id: String,
    pub navigation_generation: u64,
    pub url: String,
}

#[derive(Default, Deserialize)]
struct ReadContentRequest {
    #[serde(default)]
    expected: Option<BrowserReadExpectation>,
}

fn navigation_ack_matches(result: &BrowserNavigationResult, expected_url: &str) -> bool {
    result.ok
        && result.navigation_started
        && result.requested_url.as_deref() == Some(expected_url)
        && result
            .webview_id
            .as_deref()
            .is_some_and(|id| !id.is_empty())
        && result.url.as_deref().is_some_and(is_allowed_web_url)
        && result
            .navigation_generation
            .is_some_and(|generation| generation > 0)
}

fn content_matches_expectation(page: &PageContent, expected: &BrowserReadExpectation) -> bool {
    // Preserve extraction failures verbatim. Only successful content can be
    // rejected as stale; replacing an actual error with a generic navigation
    // mismatch would hide the reason (including native document capture).
    if !matches!(page.status.as_str(), "ok" | "non_html_document") {
        return true;
    }
    page.webview_id.as_deref() == Some(expected.webview_id.as_str())
        && page.navigation_generation == Some(expected.navigation_generation)
        && page.url == expected.url
}

fn browser_ui_attached(listeners_present: bool) -> Result<(), StatusCode> {
    if listeners_present {
        Ok(())
    } else {
        Err(StatusCode::SERVICE_UNAVAILABLE)
    }
}

async fn wait_for_navigation_ack(
    receiver: oneshot::Receiver<BrowserNavigationResult>,
    expected_url: &str,
    timeout: std::time::Duration,
) -> Result<BrowserNavigationResult, StatusCode> {
    match tokio::time::timeout(timeout, receiver).await {
        Ok(Ok(result)) if navigation_ack_matches(&result, expected_url) => Ok(result),
        Ok(Ok(_)) | Ok(Err(_)) => Err(StatusCode::BAD_GATEWAY),
        Err(_) => Err(StatusCode::GATEWAY_TIMEOUT),
    }
}

/// The web-scheme rail shared by every agent → webview entry point: only http(s)
/// may be driven into the in-app browser — never `file://` or a custom scheme.
/// The act/snapshot paths enforce the same rail in-page (`__permagentIsWebScheme`
/// in `browser_grounding.js`); this is its canonical, unit-tested expression.
pub fn is_allowed_web_url(url: &str) -> bool {
    let url = url.trim();
    url.starts_with("https://") || url.starts_with("http://")
}

/// Status distinguishes extracted content from failure modes for agent reasoning:
/// - "ok": HTML content extracted successfully
/// - "non_html_document": native document viewer; frontend captured the file
/// - "no_tab": no browser tab is open
/// - "error": tab exists but extraction failed (blank page, JS error, etc.)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageContent {
    pub title: String,
    pub url: String,
    pub content: String,
    /// "ok", "no_tab", or "error"
    /// Note: status "ok" with empty content can occur on about:blank, loading
    /// pages, or pages with content entirely in cross-origin iframes. The
    /// frontend bridge detects empty content and returns status "error" with
    /// an explanatory message, so this edge case is handled at the bridge layer.
    #[serde(default = "default_status")]
    pub status: String,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webview_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub navigation_generation: Option<u64>,
}

fn default_status() -> String {
    "ok".to_string()
}

/// POST /api/browser/content/read — MCP tool calls this to request page content.
///
/// Emits a BrowserContentRequested event on the global bus, then blocks until
/// the frontend extracts content and POSTs it to the fulfill endpoint.
///
/// Auth: same-box only — `require_loopback` (#630) plus
/// `require_bridge_credential`: the master daemon token, no proxy headers and
/// a loopback `Host`. The in-process tool reads the token from disk.
///
/// TODO(mesh): If read_browser_content moves out-of-process (Mesh skill, remote
/// agent), the loopback assumption breaks — add Bearer token auth alongside.
async fn read_content(
    State(state): State<Arc<AppState>>,
    req: Option<Json<ReadContentRequest>>,
) -> Result<Json<PageContent>, StatusCode> {
    let req = req.map(|Json(req)| req).unwrap_or_default();
    // A daemon can be running for a phone session while the desktop is closed.
    // Do not wait for a request that no browser UI can answer.
    browser_ui_attached(permagent::events::has_listeners())?;
    // `slot` owns the pending entry: every return below, and an early drop if
    // the caller disconnects mid-await, releases it.
    let (slot, rx) = state.browser_content_bridge.request();
    let expected = req.expected.clone();

    permagent::events::emit(permagent::events::PermagentEvent::new(
        permagent::events::PermagentEventType::BrowserContentRequested,
        serde_json::json!({ "request_id": slot.id(), "expected": expected }),
    ));

    match tokio::time::timeout(std::time::Duration::from_secs(10), rx).await {
        Ok(Ok(mut content)) => {
            if let Some(expected) = req.expected.as_ref() {
                if !content_matches_expectation(&content, expected) {
                    content = PageContent {
                        title: String::new(),
                        url: String::new(),
                        content: "The active browser page changed while it was being read. Retry after the requested page is active and finished loading.".to_string(),
                        status: "error".to_string(),
                        truncated: false,
                        webview_id: content.webview_id,
                        navigation_generation: content.navigation_generation,
                    };
                }
            }
            // Transient only: page content is returned to the agent for the
            // current turn and is NOT persisted to Brain/Spectral. Reading a
            // private email must not silently write its contents anywhere.
            Ok(Json(content))
        }
        Ok(Err(_)) => Err(StatusCode::INTERNAL_SERVER_ERROR),
        Err(_) => Err(StatusCode::GATEWAY_TIMEOUT),
    }
}

/// POST /api/browser/content/:request_id — frontend delivers extracted page content.
async fn fulfill_content(
    State(state): State<Arc<AppState>>,
    Path(request_id): Path<String>,
    Json(content): Json<PageContent>,
) -> StatusCode {
    if state.browser_content_bridge.fulfill(&request_id, content) {
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    }
}

#[cfg(test)]
mod navigation_result_tests {
    use super::*;

    #[tokio::test]
    async fn late_navigation_ack_is_rejected_after_request_is_dropped() {
        let bridge: Arc<BrowserNavigationBridge> = Arc::new(BrowserNavigationBridge::new());
        let (slot, _rx) = bridge.request();
        let request_id = slot.id().to_string();
        drop(slot);
        assert!(!bridge.fulfill(
            &request_id,
            BrowserNavigationResult {
                ok: true,
                navigation_started: true,
                requested_url: Some("https://example.test/".into()),
                webview_id: Some("view-1".into()),
                url: Some("https://example.test/".into()),
                navigation_generation: Some(1),
                error: None,
            }
        ));
    }

    #[tokio::test]
    async fn navigation_acknowledgements_are_bound_to_their_request_id() {
        let bridge: Arc<BrowserNavigationBridge> = Arc::new(BrowserNavigationBridge::new());
        let (slot, rx) = bridge.request();
        let stale_id = format!("{}-stale", slot.id());
        assert!(!bridge.fulfill(
            &stale_id,
            BrowserNavigationResult {
                ok: true,
                navigation_started: true,
                requested_url: Some("https://example.test/".into()),
                webview_id: Some("view-other".into()),
                url: Some("https://example.test/".into()),
                navigation_generation: Some(1),
                error: None,
            }
        ));
        assert!(bridge.fulfill(
            slot.id(),
            BrowserNavigationResult {
                ok: true,
                navigation_started: true,
                requested_url: Some("https://example.test/".into()),
                webview_id: Some("view-1".into()),
                url: Some("https://example.test/".into()),
                navigation_generation: Some(1),
                error: None,
            }
        ));
        assert_eq!(rx.await.unwrap().webview_id.as_deref(), Some("view-1"));
    }

    #[test]
    fn navigate_ready_requires_expected_request_and_finished_active_webview() {
        let result = BrowserNavigationResult {
            ok: true,
            navigation_started: true,
            requested_url: Some("https://appointments.test/".into()),
            webview_id: Some("view-1".into()),
            // Redirects are valid: the active webview reports the actual final URL.
            url: Some("https://tires.example.test/home".into()),
            navigation_generation: Some(2),
            error: None,
        };
        assert!(navigation_ack_matches(
            &result,
            "https://appointments.test/"
        ));
        assert!(!navigation_ack_matches(&result, "https://different.test/"));
        assert!(!navigation_ack_matches(
            &BrowserNavigationResult {
                navigation_started: false,
                ..result.clone()
            },
            "https://appointments.test/"
        ));
        assert!(!navigation_ack_matches(
            &BrowserNavigationResult {
                webview_id: None,
                ..result.clone()
            },
            "https://appointments.test/"
        ));
        assert!(!navigation_ack_matches(
            &BrowserNavigationResult {
                navigation_generation: Some(0),
                ..result.clone()
            },
            "https://appointments.test/"
        ));
        assert!(!navigation_ack_matches(
            &BrowserNavigationResult {
                ok: false,
                ..result
            },
            "https://appointments.test/"
        ));
    }

    #[tokio::test]
    async fn legacy_navigation_ack_without_freshness_proof_is_bad_gateway() {
        // Older UIs do not send navigation_started. The serde default must be
        // fail-closed so a stale final URL cannot be accepted as a redirect.
        let result: BrowserNavigationResult = serde_json::from_value(serde_json::json!({
            "ok": true,
            "requested_url": "https://appointments.test/",
            "webview_id": "view-1",
            "url": "https://checkout.example.test/session",
            "navigation_generation": 2
        }))
        .unwrap();
        assert!(!result.navigation_started);

        let (tx, rx) = oneshot::channel();
        tx.send(result).unwrap();
        assert_eq!(
            wait_for_navigation_ack(
                rx,
                "https://appointments.test/",
                std::time::Duration::from_secs(1),
            )
            .await
            .unwrap_err(),
            StatusCode::BAD_GATEWAY
        );
    }

    #[test]
    fn read_must_match_loaded_view_generation_and_redirected_final_url() {
        let expected = BrowserReadExpectation {
            webview_id: "view-7".into(),
            navigation_generation: 3,
            url: "https://tires.example.test/home".into(),
        };
        let page = PageContent {
            title: "Tires".into(),
            url: expected.url.clone(),
            content: "Slots".into(),
            status: "ok".into(),
            truncated: false,
            webview_id: Some(expected.webview_id.clone()),
            navigation_generation: Some(expected.navigation_generation),
        };
        assert!(content_matches_expectation(&page, &expected));
        assert!(!content_matches_expectation(
            &PageContent {
                webview_id: Some("other-view".into()),
                ..page.clone()
            },
            &expected
        ));
        assert!(!content_matches_expectation(
            &PageContent {
                navigation_generation: Some(4),
                ..page.clone()
            },
            &expected
        ));
        assert!(!content_matches_expectation(
            &PageContent {
                url: "https://old.test/".into(),
                ..page
            },
            &expected
        ));

        let document = PageContent {
            title: "Document viewer".into(),
            url: expected.url.clone(),
            content: "Saved document to /tmp/document.pdf".into(),
            status: "non_html_document".into(),
            truncated: false,
            webview_id: Some(expected.webview_id.clone()),
            navigation_generation: Some(expected.navigation_generation),
        };
        assert!(content_matches_expectation(&document, &expected));
        assert!(!content_matches_expectation(
            &PageContent {
                webview_id: Some("other-view".into()),
                ..document.clone()
            },
            &expected
        ));

        let extraction_error = PageContent {
            title: String::new(),
            url: String::new(),
            content: "Timed out waiting for page content".into(),
            status: "error".into(),
            truncated: false,
            webview_id: None,
            navigation_generation: None,
        };
        assert!(content_matches_expectation(&extraction_error, &expected));
    }

    #[test]
    fn a_closed_desktop_is_not_reported_as_an_empty_or_successful_read() {
        assert_eq!(
            browser_ui_attached(false).unwrap_err(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert!(browser_ui_attached(true).is_ok());
    }

    #[tokio::test]
    async fn missing_navigation_ack_times_out_and_rejects_late_response() {
        let bridge: Arc<BrowserNavigationBridge> = Arc::new(BrowserNavigationBridge::new());
        let (slot, rx) = bridge.request();
        let request_id = slot.id().to_string();
        assert_eq!(
            wait_for_navigation_ack(
                rx,
                "https://example.test/",
                std::time::Duration::from_millis(1),
            )
            .await
            .unwrap_err(),
            StatusCode::GATEWAY_TIMEOUT
        );
        assert!(!bridge.fulfill(
            &request_id,
            BrowserNavigationResult {
                ok: true,
                navigation_started: true,
                requested_url: Some("https://example.test/".into()),
                webview_id: Some("view-1".into()),
                url: Some("https://example.test/".into()),
                navigation_generation: Some(1),
                error: None,
            }
        ));
    }

    #[tokio::test]
    async fn wrong_page_ack_is_a_bad_gateway_failure() {
        let (tx, rx) = oneshot::channel();
        tx.send(BrowserNavigationResult {
            ok: true,
            navigation_started: false,
            requested_url: Some("https://new.test/".into()),
            webview_id: Some("view-1".into()),
            url: Some("https://old.test/".into()),
            navigation_generation: Some(1),
            error: None,
        })
        .unwrap();
        assert_eq!(
            wait_for_navigation_ack(rx, "https://new.test/", std::time::Duration::from_secs(1),)
                .await
                .unwrap_err(),
            StatusCode::BAD_GATEWAY
        );
    }
}

#[derive(serde::Deserialize)]
struct NavigateRequest {
    url: String,
}

/// POST /api/browser/navigate — the agent asks the in-app browser to open a
/// URL (#567). Waits for a matching UI acknowledgement after it creates and
/// selects the webview; only then can an immediate read target that tab. Only
/// http(s) URLs are accepted — the agent cannot drive custom schemes into it.
async fn navigate(
    State(state): State<Arc<AppState>>,
    Json(req): Json<NavigateRequest>,
) -> Result<Json<BrowserNavigationResult>, StatusCode> {
    let url = req.url.trim();
    if !is_allowed_web_url(url) {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    // Enforce the control-plane guard at the trust boundary (the route), not only
    // in the MCP-tool caller — a direct POST must not be able to open the
    // Permagent control-plane origin in the in-app webview.
    if permagent::agents::platform_extensions::browser::reject_control_plane(url).is_err() {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    // No UI attached = nobody to open the page. The event bus drops silently
    // in that case, so without this the agent would report "opened it" to a
    // phone user whose Mac has the app closed. 503 lets the caller say the
    // true thing instead.
    if browser_ui_attached(permagent::events::has_listeners()).is_err() {
        tracing::info!(
            target: "permagentd::browser",
            %url,
            "navigate refused: no desktop UI attached"
        );
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    const NAVIGATION_ACK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);
    let deadline = tokio::time::Instant::now() + NAVIGATION_ACK_TIMEOUT;
    let deadline_unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .saturating_add(NAVIGATION_ACK_TIMEOUT.as_millis()) as u64;
    let (slot, rx) = state.browser_navigation_bridge.request();
    let request_id = slot.id().to_string();
    tracing::info!(target: "permagentd::browser", %url, request_id, "agent navigate request");
    permagent::events::emit(permagent::events::PermagentEvent::new(
        permagent::events::PermagentEventType::BrowserNavigateRequested,
        serde_json::json!({ "url": url, "request_id": request_id, "deadline_unix_ms": deadline_unix_ms }),
    ));
    wait_for_navigation_ack(
        rx,
        url,
        deadline.saturating_duration_since(tokio::time::Instant::now()),
    )
    .await
    .map(Json)
}

/// One observed end-to-end app navigation, including tab creation and UI latency.
/// The bridge rejects a missing, stale or mismatched navigation generation.
pub(crate) async fn observe_project_load(state: &Arc<AppState>, url: &str) -> Option<u128> {
    let target = reqwest::Url::parse(url).ok()?;
    let start = tokio::time::Instant::now();
    let Json(receipt) = navigate(
        State(Arc::clone(state)),
        Json(NavigateRequest { url: url.into() }),
    )
    .await
    .ok()?;
    let actual = reqwest::Url::parse(receipt.url.as_deref()?).ok()?;
    (target.origin() == actual.origin()).then(|| start.elapsed().as_millis())
}

/// The browser UI completes the matching navigation request after selecting
/// the newly created tab. Unknown/late acknowledgements are rejected.
async fn complete_navigation(
    State(state): State<Arc<AppState>>,
    Path(request_id): Path<String>,
    Json(result): Json<BrowserNavigationResult>,
) -> StatusCode {
    if state.browser_navigation_bridge.fulfill(&request_id, result) {
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    }
}

/// A replayed or delayed navigate event may outlive its HTTP caller. Confirm
/// the UUID is still owned by an active route before the UI creates a tab.
async fn navigation_pending(
    State(state): State<Arc<AppState>>,
    Path(request_id): Path<String>,
) -> StatusCode {
    if state.browser_navigation_bridge.is_pending(&request_id) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/browser/navigate", axum::routing::post(navigate))
        .route(
            "/api/browser/navigate/{request_id}/complete",
            post(complete_navigation),
        )
        .route(
            "/api/browser/navigate/{request_id}/pending",
            post(navigation_pending),
        )
        .route("/api/browser/content/read", post(read_content))
        .route("/api/browser/content/{request_id}", post(fulfill_content))
        // Same-box only (#630). `tailscale serve` and a tunnel both reach the
        // daemon from localhost, so the peer alone proves nothing: the loopback
        // peer plus the bridge/master credential (F1), then no proxy headers, a
        // loopback Host and the credential again.
        .layer(axum::middleware::from_fn_with_state(
            crate::middleware::loopback::BridgeAuth::from_app(&state),
            crate::middleware::loopback::require_bridge_credential,
        ))
        .layer(axum::middleware::from_fn_with_state(
            crate::middleware::loopback::BridgeAuth::from_app(&state),
            crate::middleware::loopback::require_loopback,
        ))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The leak the RAII slot exists to close: a request abandoned before
    /// fulfill or timeout used to sit in the map forever.
    #[test]
    fn dropping_a_slot_releases_its_pending_entry() {
        let bridge: Arc<PendingBridge<u32>> = Arc::new(PendingBridge::new());
        assert_eq!(bridge.pending_count(), 0);

        {
            let (_slot, _rx) = bridge.request();
            assert_eq!(bridge.pending_count(), 1);
        } // caller goes away here — no fulfill, no cancel

        assert_eq!(
            bridge.pending_count(),
            0,
            "an abandoned request must not leak its slot"
        );
    }

    #[test]
    fn navigation_pending_check_tracks_request_slot_lifetime() {
        let bridge: Arc<PendingBridge<u32>> = Arc::new(PendingBridge::new());
        let (slot, _rx) = bridge.request();
        let id = slot.id().to_string();
        assert!(bridge.is_pending(&id));
        drop(slot);
        assert!(
            !bridge.is_pending(&id),
            "expired requests cannot start a tab"
        );
    }

    #[test]
    fn concurrent_requests_get_independent_slots_and_each_releases() {
        let bridge: Arc<PendingBridge<u32>> = Arc::new(PendingBridge::new());
        let (a, _rx_a) = bridge.request();
        let (b, _rx_b) = bridge.request();
        assert_ne!(a.id(), b.id(), "ids must not collide");
        assert_eq!(bridge.pending_count(), 2);

        let a_id = a.id().to_string();
        drop(a);
        // Dropping one leaves the other intact — slots are independent.
        assert_eq!(bridge.pending_count(), 1);
        assert!(
            !bridge.fulfill(&a_id, 1),
            "a released slot must not accept a result"
        );
        assert!(bridge.fulfill(b.id(), 2), "the live slot still fulfills");
    }

    #[tokio::test]
    async fn a_fulfilled_request_delivers_its_value() {
        let bridge: Arc<PendingBridge<u32>> = Arc::new(PendingBridge::new());
        let (slot, rx) = bridge.request();
        assert!(bridge.fulfill(slot.id(), 42));
        assert_eq!(rx.await.unwrap(), 42);
        // fulfill removed the entry; the guard's drop is then a no-op.
        assert_eq!(bridge.pending_count(), 0);
    }

    #[test]
    fn web_scheme_guard_allows_only_http_s() {
        assert!(is_allowed_web_url("https://example.com"));
        assert!(is_allowed_web_url("http://example.com/path?q=1"));
        assert!(is_allowed_web_url("  https://trimmed.example  "));
        // The class the guard exists to reject: no local files, no custom schemes.
        assert!(!is_allowed_web_url("file:///etc/passwd"));
        assert!(!is_allowed_web_url("about:blank"));
        assert!(!is_allowed_web_url("javascript:alert(1)"));
        assert!(!is_allowed_web_url("data:text/html,<h1>x"));
        assert!(!is_allowed_web_url("permagent://build"));
        assert!(!is_allowed_web_url("ftp://example.com"));
        assert!(!is_allowed_web_url(""));
        assert!(!is_allowed_web_url("example.com"));
    }

    #[tokio::test]
    async fn bridge_fulfills_the_matching_request() {
        let bridge: Arc<PendingBridge<u32>> = Arc::new(PendingBridge::new());
        let (slot, rx) = bridge.request();
        assert!(bridge.fulfill(slot.id(), 42), "known id must fulfill");
        assert_eq!(rx.await.unwrap(), 42);
    }

    #[tokio::test]
    async fn bridge_reports_unknown_and_released_ids() {
        let bridge: Arc<PendingBridge<u32>> = Arc::new(PendingBridge::new());
        assert!(!bridge.fulfill("nope", 1), "unknown id must be false");

        let (slot, rx) = bridge.request();
        let id = slot.id().to_string();
        // Dropping the slot is what cancellation IS now — the explicit
        // `cancel` call it replaces could only ever cover the paths someone
        // remembered to write.
        drop(slot);
        assert!(!bridge.fulfill(&id, 7), "released id must be false");
        assert!(rx.await.is_err(), "sender dropped -> receiver errors");
    }
}
