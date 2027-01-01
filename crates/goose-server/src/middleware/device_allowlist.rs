//! What a paired device may call.
//!
//! A device token sits on a phone that can be lost or copied, so it gets the
//! routes the phone app really calls and nothing else: default deny. The check
//! itself runs inside the authentication middlewares (`auth.rs`), so a router
//! that authenticates cannot forget it. Design:
//! `docs/design/PAIRED_DEVICE_ACCESS_AND_FACE_ID_2026-12-22.md`, Part 1.
//!
//! Some of these routes are also limited in WHAT a device may send; those rules
//! live in the handlers. `tests/device_allowlist.rs` reads the Swift sources and
//! fails when this table and the app disagree.

use axum::http::Method;

/// The body of a list refusal. Distinct from every field-rule message, so a log
/// (and a test) can tell "not your route" from "not with that value".
pub const DEVICE_REFUSAL: &str = "This can only be done in the Permagent app on your Mac.";

/// `(method, MatchedPath template)`, spelled exactly as the router spells it.
pub const DEVICE_ROUTES: &[(&str, &str)] = &[
    // Pairing and this device's own record.
    ("GET", "/api/henry/status"),
    ("GET", "/api/hub/identity"),
    ("POST", "/api/devices/{id}/revoke"),
    ("POST", "/api/devices/{id}/watch-credential"),
    ("POST", "/api/devices/me/push-token"),
    ("DELETE", "/api/devices/me/push-token"),
    ("GET", "/api/devices/me/latest-conversation-alert"),
    ("POST", "/api/devices/me/approval-challenge"),
    // Home, to-dos, agents.
    ("GET", "/api/activity"),
    ("GET", "/api/agent/identity"),
    ("GET", "/api/agents/roster"),
    ("GET", "/api/cards/due"),
    ("GET", "/api/goals/active"),
    ("GET", "/integrations"),
    // Projects, notes, meetings, capture.
    ("GET", "/api/projects"),
    ("GET", "/api/projects/{id}"),
    ("GET", "/api/projects/{id}/notes"),
    ("POST", "/api/projects/{id}/notes"),
    ("GET", "/api/projects/{id}/people"),
    ("POST", "/api/projects/{id}/recordings/{recording_id}/note"),
    ("GET", "/api/projects/{id}/recordings/{recording_id}/triage"),
    ("GET", "/api/projects/{project_id}/columns"),
    ("POST", "/api/projects/{project_id}/cards"),
    (
        "POST",
        "/api/projects/{project_id}/cards/{card_id}/dismiss-due",
    ),
    ("GET", "/api/meetings/{id}"),
    ("POST", "/api/captures"),
    ("POST", "/api/dictation/transcribe"),
    // Decisions and staged work.
    ("GET", "/api/decisions"),
    ("POST", "/api/decisions/{id}/answer"),
    ("GET", "/api/voice/requests"),
    ("POST", "/api/voice/requests"),
    // Chat.
    ("GET", "/api/chat/current-session"),
    ("POST", "/api/chat/current-session"),
    ("POST", "/api/chat/current-session/new"),
    ("GET", "/api/sessions"),
    ("POST", "/api/sessions"),
    ("GET", "/api/sessions/{session_id}"),
    ("DELETE", "/api/sessions/{session_id}"),
    ("GET", "/sessions/{id}/events"),
    ("POST", "/sessions/{id}/reply"),
    ("POST", "/sessions/{id}/private-media/reply"),
    // Settings the phone offers.
    ("GET", "/config"),
    ("GET", "/config/providers"),
    ("POST", "/config/read"),
    ("POST", "/config/upsert"),
    ("POST", "/config/model-route"),
    // Schedules: run and stop, never create or edit.
    ("GET", "/schedule/list"),
    ("POST", "/schedule/{id}/run_now"),
    ("POST", "/schedule/{id}/pause"),
    ("POST", "/schedule/{id}/unpause"),
    ("POST", "/schedule/{id}/kill"),
    // Voice settings.
    ("GET", "/voice/pronunciations"),
    ("PUT", "/voice/pronunciations"),
    ("GET", "/voice/pronunciations/unresolved"),
    ("DELETE", "/voice/pronunciations/{word}"),
    ("GET", "/voice/speaker/models"),
    ("POST", "/voice/speaker/models/download"),
];

/// Whether a paired device may make this request. No matched route is a refusal,
/// and so is every method not listed, HEAD included.
pub fn device_route_allowed(method: &Method, matched_path: Option<&str>) -> bool {
    matched_path.is_some_and(|path| {
        DEVICE_ROUTES
            .iter()
            .any(|(m, p)| *m == method.as_str() && *p == path)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_listed_method_and_template_is_allowed() {
        assert!(device_route_allowed(
            &Method::GET,
            Some("/api/projects/{id}")
        ));
        for (method, path) in [
            (Method::HEAD, Some("/api/projects/{id}")),
            (Method::OPTIONS, Some("/api/projects/{id}")),
            (Method::PATCH, Some("/api/projects/{id}")),
            (Method::GET, Some("/api/projects/abc")),
            (Method::GET, Some("/api/projects/{id}/")),
            (Method::GET, None),
        ] {
            assert!(
                !device_route_allowed(&method, path),
                "{method} {path:?} must be refused"
            );
        }
    }
}
