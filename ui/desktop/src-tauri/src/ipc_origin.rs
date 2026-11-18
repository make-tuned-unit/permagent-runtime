//! Origin guard for the app's own `#[tauri::command]`s.
//!
//! Tauri hands EVERY webview the command bridge (`window.__TAURI_INTERNALS__`),
//! whatever URL it loads, and it does not check the caller's origin for app
//! commands unless the app declares an ACL manifest (tauri 2.11.0
//! `webview/mod.rs` `on_message`: "we only check ACL on plugin commands or if
//! the app defined its ACL manifest"). The in-app browser loads third-party
//! pages in such webviews (`browser-<n>`, `browser-popup-<n>`), so without this
//! guard a remote page could call `get_daemon_token`, spawn PTYs, and so on.
//!
//! [`guard`] wraps the `generate_handler!` closure: every app command is
//! refused unless the CALLING webview's current URL is the app's own origin.
//! The decision is by URL (scheme + host + port), never by window label: pane
//! windows and remote webviews share the `browser-` prefix.
//!
//! There is deliberately NO per-command exception for remote pages. Every
//! script the app injects into a browser webview (`browser_links.js`,
//! `browser_grounding.js`, the `eval`s in `browser.rs`) talks to Rust through
//! native hooks (`on_new_window`, `on_page_load`, `eval` return values), never
//! through `invoke`. See docs/qa/IPC_ORIGIN_INVENTORY_2026-11-18.md.
//!
//! LIMITS (also in the inventory): the handler only sees the webview's
//! TOP-LEVEL url, not the url of the frame that sent the message. A remote
//! iframe inside an app-origin page would pass. The ACL-manifest route, which
//! uses the sending frame's origin, closes that and is the planned follow-up.

use std::collections::HashSet;
use std::sync::Mutex;

use tauri::ipc::Invoke;
use tauri::{Manager, Runtime};
use url::Url;

/// What a refused page is told. Fixed on purpose: no URL, command or reason
/// from the caller is echoed back to it.
pub const REJECTION: &str = "This page is not allowed to call Permagent commands.";

/// Upper bound on distinct (command, origin) pairs logged, so a hostile page
/// cannot grow the set (or the log) without limit.
const MAX_LOGGED_PAIRS: usize = 256;

/// True when `url` is one of the app's own origins.
///
/// Accepted, and nothing else:
///   * packaged macOS/Linux: `tauri://localhost` (no port, no userinfo);
///   * packaged Windows (cfg windows only): `http(s)://tauri.localhost`;
///   * when `dev_url` is `Some` (debug + dev builds only, see [`dev_url_for`]):
///     exactly its scheme, host and port. `localhost` and `127.0.0.1` are
///     different hosts here: the dev server is configured as `localhost`, so a
///     page on `127.0.0.1:<port>` is NOT accepted.
///
/// `about:`, `data:`, `blob:`, `file:` and every other scheme are refused, as
/// is any URL carrying userinfo. Hosts compare ASCII case-insensitively; the
/// `url` crate has already lower-cased scheme and (for http/https) host.
pub fn is_app_origin(url: &Url, dev_url: Option<&Url>) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };

    // Packaged build, custom protocol.
    if url.scheme() == "tauri" && url.port().is_none() && host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    // Packaged build on Windows: wry serves the protocol as http(s)://tauri.localhost.
    if cfg!(windows)
        && matches!(url.scheme(), "http" | "https")
        && url.port().is_none()
        && host.eq_ignore_ascii_case("tauri.localhost")
    {
        return true;
    }
    // Dev server.
    if let Some(dev) = dev_url {
        if matches!(dev.scheme(), "http" | "https") && dev.username().is_empty() {
            if let Some(dev_host) = dev.host_str() {
                return url.scheme() == dev.scheme()
                    && host.eq_ignore_ascii_case(dev_host)
                    && url.port_or_known_default() == dev.port_or_known_default()
                    && url.port_or_known_default().is_some();
            }
        }
    }
    false
}

/// The dev-server origin to accept, or `None` outside debug dev runs.
pub fn dev_url_for(configured: Option<&Url>) -> Option<&Url> {
    if cfg!(debug_assertions) && tauri::is_dev() {
        configured
    } else {
        None
    }
}

/// May a browser webview (remote pages) navigate to `url`?
///
/// Only `http:`/`https:` with a host, and never the app's own origin. This is
/// what stops a remote page turning its webview into an app-origin caller by
/// navigating it to `tauri://localhost/..` (or `asset:`, `ipc:`, `file:`), and
/// on Windows to `http(s)://tauri.localhost`. `data:`, `blob:`, `about:` and
/// `javascript:` are refused too. NOTE: WebKit calls the navigation hook for
/// subframes as well, so an iframe loading `data:`/`blob:`/`about:srcdoc` is
/// also refused.
pub fn browser_may_navigate(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https") && url.host_str().is_some() && !is_app_origin(url, None)
}

/// Same rule for the sign-in popup window, which is created on `about:blank`
/// and then receives the opener's pending navigation, so exactly
/// `about:blank` must pass.
pub fn popup_may_navigate(url: &Url) -> bool {
    browser_may_navigate(url) || url.as_str() == "about:blank"
}

fn log_refused_navigation(url: &Url) {
    let origin = origin_label(url);
    if !already_logged("navigation", &origin) {
        eprintln!("[permagent-app] browser: navigation to {origin} refused (only http/https allowed)");
    }
}

/// `on_navigation` handler for browser child webviews.
pub fn browser_navigation_filter() -> impl Fn(&Url) -> bool + Send + 'static {
    |url: &Url| {
        let ok = browser_may_navigate(url);
        if !ok {
            log_refused_navigation(url);
        }
        ok
    }
}

/// `on_navigation` handler for sign-in popup windows.
pub fn popup_navigation_filter() -> impl Fn(&Url) -> bool + Send + 'static {
    |url: &Url| {
        let ok = popup_may_navigate(url);
        if !ok {
            log_refused_navigation(url);
        }
        ok
    }
}

/// A short, log-safe description of an origin: scheme and host only, never the
/// path, query, fragment, userinfo or port.
pub fn origin_label(url: &Url) -> String {
    let host = url.host_str().unwrap_or("");
    sanitize(&format!("{}://{}", url.scheme(), host), 80)
}

/// Keep only characters that are safe in a log line, and cap the length.
pub fn sanitize(raw: &str, max: usize) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '/' | '|' | '[' | ']'))
        .take(max)
        .collect()
}

fn already_logged(command: &str, origin: &str) -> bool {
    static SEEN: Mutex<Option<HashSet<String>>> = Mutex::new(None);
    let key = format!("{command}\u{1f}{origin}");
    let mut guard = match SEEN.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    let set = guard.get_or_insert_with(HashSet::new);
    if set.len() >= MAX_LOGGED_PAIRS {
        // Full: treat as already logged rather than growing without bound.
        return true;
    }
    !set.insert(key)
}

/// Wrap the app's command handler so it only runs for app-origin callers.
///
/// `handler` is the value of `tauri::generate_handler![..]`. A refused call is
/// rejected with [`REJECTION`] and the wrapper returns `true` ("handled") so
/// Tauri does not also answer "command not found". If the caller's URL cannot
/// be read, the call is refused (fail closed).
pub fn guard<R, F>(handler: F) -> impl Fn(Invoke<R>) -> bool + Send + Sync + 'static
where
    R: Runtime,
    F: Fn(Invoke<R>) -> bool + Send + Sync + 'static,
{
    move |invoke: Invoke<R>| {
        let webview = invoke.message.webview_ref();
        let verdict: Result<(), String> = match webview.url() {
            Ok(current) => {
                let dev = dev_url_for(webview.config().build.dev_url.as_ref());
                if is_app_origin(&current, dev) {
                    Ok(())
                } else {
                    Err(origin_label(&current))
                }
            }
            Err(_) => Err("unreadable".to_string()),
        };
        match verdict {
            Ok(()) => handler(invoke),
            Err(origin) => {
                let command = sanitize(invoke.message.command(), 64);
                if !already_logged(&command, &origin) {
                    eprintln!(
                        "[permagent-app] ipc refused: command={command} origin={origin} (not the app origin)"
                    );
                }
                invoke.resolver.reject(REJECTION);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap_or_else(|e| panic!("test url {s}: {e}"))
    }
    fn dev() -> Url {
        u("http://localhost:5273")
    }

    #[test]
    fn packaged_origin_is_accepted() {
        for s in [
            "tauri://localhost",
            "tauri://localhost/",
            "tauri://localhost/index.html?view=chat&session=abc#/settings",
            "TAURI://localhost/",
            "tauri://LOCALHOST/",
        ] {
            assert!(is_app_origin(&u(s), None), "{s} must be the app origin");
        }
    }

    #[test]
    fn packaged_origin_lookalikes_are_refused() {
        for s in [
            "tauri://localhost:8080/",
            "tauri://localhost.evil.com/",
            "tauri://evil.com/",
            "tauri://tauri.localhost/",
            "tauri://localhost@evil.com/",
            "tauri://user@localhost/",
            "tauri://user:pw@localhost/",
            "tauri.localhost://localhost/",
            "tauri://localhost.@x/",
        ] {
            assert!(!is_app_origin(&u(s), None), "{s} must be refused");
        }
    }

    #[test]
    fn http_tauri_localhost_is_app_origin_only_on_windows() {
        for s in ["http://tauri.localhost/", "https://tauri.localhost/index.html"] {
            assert_eq!(is_app_origin(&u(s), None), cfg!(windows), "{s}");
        }
        // Look-alikes are refused everywhere.
        for s in [
            "http://tauri.localhost.evil.com/",
            "http://evil.tauri.localhost/",
            "http://tauri.localhost:8080/",
            "http://tauri.localhost@evil.com/",
        ] {
            assert!(!is_app_origin(&u(s), None), "{s} must be refused");
        }
    }

    #[test]
    fn dev_origin_is_accepted_only_when_given() {
        let d = dev();
        for s in [
            "http://localhost:5273/",
            "http://localhost:5273/index.html?view=pane#x",
            "HTTP://LOCALHOST:5273/",
        ] {
            assert!(is_app_origin(&u(s), Some(&d)), "{s} must be the dev origin");
            assert!(!is_app_origin(&u(s), None), "{s} must be refused without a dev url");
        }
    }

    #[test]
    fn dev_origin_near_misses_are_refused() {
        let d = dev();
        for s in [
            "http://localhost:5274/",
            "http://localhost/",
            "http://localhost:80/",
            "https://localhost:5273/",
            "http://127.0.0.1:5273/",
            "http://[::1]:5273/",
            "http://localhost.:5273/",
            "http://localhost.example.com:5273/",
            "http://notlocalhost:5273/",
            "http://localhost@evil.com:5273/",
            "http://localhost:5273@evil.com/",
            "http://user:pw@localhost:5273/",
            "http://user@localhost:5273/",
        ] {
            assert!(!is_app_origin(&u(s), Some(&d)), "{s} must be refused");
        }
    }

    #[test]
    fn dev_url_that_is_not_http_never_widens_the_guard() {
        for bad in ["file:///tmp/x", "data:text/plain,hi", "tauri://localhost", "about:blank"] {
            let d = u(bad);
            assert!(!is_app_origin(&u("file:///tmp/x"), Some(&d)), "{bad}");
            assert!(!is_app_origin(&u("about:blank"), Some(&d)), "{bad}");
            assert!(!is_app_origin(&u("data:text/plain,hi"), Some(&d)), "{bad}");
        }
    }

    #[test]
    fn remote_and_opaque_pages_are_refused() {
        let d = dev();
        for s in [
            "https://example.com/",
            "http://example.com:5273/",
            "https://accounts.google.com/o/oauth2/auth?x=1",
            "file:///Users/someone/page.html",
            "about:blank",
            "about:srcdoc",
            "data:text/html,<script>1</script>",
            "blob:https://example.com/3f1c2d6a-0000-0000-0000-000000000000",
            "blob:tauri://localhost/3f1c2d6a-0000-0000-0000-000000000000",
            "blob:http://localhost:5273/3f1c2d6a-0000-0000-0000-000000000000",
            "javascript:alert(1)",
            "ws://localhost:5273/",
            "ftp://localhost/",
        ] {
            assert!(!is_app_origin(&u(s), None), "{s} must be refused (no dev)");
            assert!(!is_app_origin(&u(s), Some(&d)), "{s} must be refused (dev)");
        }
    }

    #[test]
    fn origin_label_drops_path_query_fragment_userinfo_and_port() {
        let l = origin_label(&u("https://user:pw@Example.com:8443/a/b?token=secret#frag"));
        assert_eq!(l, "https://example.com");
        assert!(!l.contains("secret") && !l.contains("pw") && !l.contains("8443"));
        assert_eq!(origin_label(&u("about:blank")), "about://");
        assert_eq!(origin_label(&u("data:text/html,hi")), "data://");
    }

    #[test]
    fn sanitize_strips_control_and_hostile_characters_and_caps_length() {
        assert_eq!(sanitize("get_daemon_token", 64), "get_daemon_token");
        assert_eq!(sanitize("plugin:fs|read\n\x1b[31m evil", 64), "plugin:fs|read[31mevil");
        assert_eq!(sanitize(&"a".repeat(500), 64).len(), 64);
    }

    #[test]
    fn each_command_origin_pair_is_logged_once() {
        assert!(!already_logged("unit_test_cmd", "https://a.example"));
        assert!(already_logged("unit_test_cmd", "https://a.example"));
        assert!(!already_logged("unit_test_cmd", "https://b.example"));
        assert!(!already_logged("unit_test_cmd_2", "https://a.example"));
    }

    #[test]
    fn rejection_text_echoes_nothing_from_the_caller() {
        assert!(!REJECTION.contains("http"));
        assert!(!REJECTION.contains("://"));
    }

    #[test]
    fn browsers_navigate_only_to_http_and_https() {
        for s in [
            "http://example.com/",
            "https://example.com/a?b=c#d",
            "HTTPS://EXAMPLE.COM/",
            "http://localhost:3000/",
            "http://127.0.0.1:5273/",
        ] {
            assert!(browser_may_navigate(&u(s)), "{s} must be allowed");
        }
        for s in [
            "tauri://localhost/index.html",
            "TAURI://LOCALHOST/",
            "tauri://localhost/index.html?view=pane&kind=terminal",
            "asset://localhost/etc/passwd",
            "ipc://localhost/get_daemon_token",
            "file:///etc/passwd",
            "data:text/html,<script>1</script>",
            "blob:https://example.com/3f1c2d6a-0000-0000-0000-000000000000",
            "javascript:alert(1)",
            "about:blank",
            "about:srcdoc",
            "ftp://example.com/",
            "ws://example.com/",
            "view-source:https://example.com/",
        ] {
            assert!(!browser_may_navigate(&u(s)), "{s} must be refused");
        }
    }

    #[test]
    fn windows_app_origin_cannot_be_navigated_to_by_a_remote_page() {
        // http(s)://tauri.localhost is the app on Windows only.
        for s in ["http://tauri.localhost/", "https://tauri.localhost/index.html"] {
            assert_eq!(browser_may_navigate(&u(s)), !cfg!(windows), "{s}");
        }
    }

    #[test]
    fn popup_may_also_load_exactly_about_blank() {
        assert!(popup_may_navigate(&u("about:blank")));
        assert!(popup_may_navigate(&u("https://accounts.google.com/o/oauth2/v2/auth?x=1")));
        for s in [
            "about:blank#x",
            "about:blank?x",
            "about:srcdoc",
            "tauri://localhost/index.html",
            "file:///etc/passwd",
            "data:text/html,hi",
            "blob:https://example.com/x",
            "javascript:alert(1)",
        ] {
            assert!(!popup_may_navigate(&u(s)), "{s} must be refused");
        }
    }

    /// Source guard: the handler must stay wrapped, otherwise the whole file
    /// is dead code. Needles are assembled so they do not match this test.
    #[test]
    fn main_wraps_the_handler_in_the_guard() {
        let main = include_str!("main.rs");
        assert!(
            main.contains(concat!("ipc_origin::", "guard(tauri::generate_handler![")),
            "main.rs must wrap generate_handler! in ipc_origin::guard"
        );
    }
}
