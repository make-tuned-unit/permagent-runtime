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
//! Two more layers keep the URL check honest:
//!   * browser webviews and sign-in popups get a per-webview navigation filter
//!     ([`browser_may_navigate`]) so a remote page can never head for the app;
//!   * every OTHER webview (main, chat, pane windows) gets the global
//!     navigation hook [`app_window_hook`] / [`app_window_may_navigate`]: while
//!     such a window sits on the app origin it may only navigate to the app
//!     origin. `Webview::url()` is WebKit's live URL, which names the
//!     DESTINATION as soon as a navigation passes policy while the old
//!     document's script still runs; without this hook a remote page that
//!     reached an app window could set `location='tauri://localhost/'` and keep
//!     calling commands in that gap.
//!
//! KNOWN EXEMPTION (not covered here, by Tauri design): the plugin command
//! `plugin:__TAURI_CHANNEL__|fetch` skips the ACL (tauri 2.11.0
//! `webview/mod.rs:1822`) and reads from an app-global queue, so any future use
//! of `tauri::ipc::Channel` would be stealable by a remote tab. The app uses no
//! Channel today; do not add one without closing this.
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

/// The float is an app-origin webview, so origin checks alone would give it
/// every app command. Its UI only needs the native Reduce Transparency read;
/// event listeners and window movement use Tauri plugins constrained by its
/// capability. Keep this exact-label, exact-command exception deliberately
/// small. `increase_contrast` currently has no native command and is not
/// granted here.
const FLOAT_WINDOW_LABEL: &str = "henry-float";
const FLOAT_APP_COMMANDS: &[&str] = &["reduce_transparency"];

/// Whether a custom application command is available to a window label.
/// All non-float windows retain the existing app-origin command surface.
fn command_allowed_for_label(label: &str, command: &str) -> bool {
    label != FLOAT_WINDOW_LABEL || FLOAT_APP_COMMANDS.contains(&command)
}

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

/// May a browser webview (remote pages, including their subframes) navigate to
/// `url`? Everything is allowed EXCEPT the app's own origin and protocols:
///   * schemes `tauri`, `asset`, `ipc` (any host);
///   * `http(s)://tauri.localhost` (any port, on every platform: it is never a
///     real web site, and on Windows it is the app);
///   * anything `is_app_origin(url, dev_url)` accepts (so the debug dev origin
///     too, when given);
///   * `file:`.
/// `about:*`, `data:`, `blob:`, `javascript:`, `ws:` etc. stay allowed: real
/// sites use them in subframes (WebKit calls the hook for every frame and the
/// hook cannot tell which), and the IPC guard already refuses every one of
/// them as a command caller. This filter exists only to stop a remote page
/// turning its webview into an app-origin caller by navigating to the app.
pub fn browser_may_navigate(url: &Url, dev_url: Option<&Url>) -> bool {
    if matches!(url.scheme(), "tauri" | "asset" | "ipc" | "file") {
        return false;
    }
    if matches!(url.scheme(), "http" | "https") {
        if let Some(host) = url.host_str() {
            if host
                .trim_end_matches('.')
                .eq_ignore_ascii_case("tauri.localhost")
            {
                return false;
            }
        }
    }
    !is_app_origin(url, dev_url)
}

/// The sign-in popup follows the same rule (`about:blank`, its initial load,
/// is simply allowed).
pub fn popup_may_navigate(url: &Url, dev_url: Option<&Url>) -> bool {
    browser_may_navigate(url, dev_url)
}

/// Navigation rule for NON-browser webviews (main, chat, pane windows), by URL
/// only, never by label. `current` is the webview's live URL, `target` the
/// navigation being decided (the hook fires for subframes too).
///   * `current` not app-origin (browser tabs, popups, `about:blank`): allow;
///     the per-webview filters decide.
///   * `current` app-origin: allow only an app-origin target, `about:blank` /
///     `about:srcdoc`, or a `blob:` URL whose own origin is the app origin
///     (the sandboxed PDF frame). Everything else, remote pages included, is
///     refused, so an app window cannot be sent to a remote document.
pub fn app_window_may_navigate(current: &Url, target: &Url, dev_url: Option<&Url>) -> bool {
    app_window_may_navigate_sticky(Some(current), false, target, dev_url)
}

/// Sticky form of the app-window rule. `ever_app_origin` is true when this
/// webview has EVER been seen on the app origin; such a webview keeps the
/// target restriction whatever its current URL reads as (unreadable, a
/// top-level `about:blank`, an app `blob:` page), so the hook cannot be
/// switched off by getting the current URL to stop looking like the app.
/// A webview never seen on the app origin is left to its own filters.
pub fn app_window_may_navigate_sticky(
    current: Option<&Url>,
    ever_app_origin: bool,
    target: &Url,
    dev_url: Option<&Url>,
) -> bool {
    let on_app = ever_app_origin || current.is_some_and(|c| is_app_origin(c, dev_url));
    if !on_app {
        return true;
    }
    // Reuse the stateless rule with an app-origin `current`.
    app_window_target_allowed(target, dev_url)
}

fn app_window_target_allowed(target: &Url, dev_url: Option<&Url>) -> bool {
    if is_app_origin(target, dev_url) {
        return true;
    }
    match target.scheme() {
        "about" => matches!(target.as_str(), "about:blank" | "about:srcdoc"),
        "blob" => Url::parse(target.path())
            .map(|inner| is_app_origin(&inner, dev_url))
            .unwrap_or(false),
        _ => false,
    }
}

/// Labels of webviews that have ever had an app-origin current URL.
fn ever_app_origin_labels() -> std::sync::MutexGuard<'static, HashSet<String>> {
    static SET: std::sync::OnceLock<Mutex<HashSet<String>>> = std::sync::OnceLock::new();
    match SET.get_or_init(|| Mutex::new(HashSet::new())).lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// The webview's current URL, read without ever panicking. wry's own `url()`
/// panics on a nil `WKWebView.URL` or an unparseable one, and a caught panic
/// poisons tauri-runtime-wry's per-webview mutex (`lib.rs:197-248`), after
/// which every dispatcher call panics. So on macOS read `-[WKWebView URL]`
/// directly through `with_webview`, which runs inline on the main thread
/// (`lib.rs:239`; the navigation hook is on the main thread) and fills a slot.
/// `None` = unreadable. Elsewhere (WebView2, WebKitGTK) `url()` is used: those
/// do not report a nil URL.
#[cfg(target_os = "macos")]
pub fn current_url_nil_safe<R: Runtime>(webview: &tauri::Webview<R>) -> Option<Url> {
    // A channel, not a shared slot: on the main thread the closure runs inline
    // and the value is ready at once; from any other thread (the ipc://
    // custom-protocol handler may not be on the main thread) the closure is
    // queued to the main thread and we wait for it, as `url()` does, but with
    // a bound so a wedged main thread cannot hang us (None = unreadable).
    let (tx, rx) = std::sync::mpsc::channel::<Option<String>>();
    webview
        .with_webview(move |w| {
            let read = objc2::exception::catch(std::panic::AssertUnwindSafe(|| unsafe {
                use objc2::msg_send;
                use objc2::runtime::AnyObject;
                use objc2_foundation::NSString;
                let wk: *mut AnyObject = w.inner() as *mut _ as *mut AnyObject;
                if wk.is_null() {
                    return None;
                }
                let url: *mut AnyObject = msg_send![wk, URL];
                if url.is_null() {
                    return None;
                }
                let text: *mut AnyObject = msg_send![url, absoluteString];
                if text.is_null() {
                    return None;
                }
                Some((&*(text as *const NSString)).to_string())
            }));
            let _ = tx.send(read.ok().flatten());
            // SAFETY: `w` is owned by this closure and not used after this.
            unsafe { release_platform_webview(&w) };
        })
        .ok()?;
    let text = rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .ok()
        .flatten()?;
    Url::parse(&text).ok()
}

/// Release the three pointers tauri-runtime-wry hands a `with_webview` closure.
/// The runtime passes them through `Retained::into_raw` (+1 retained,
/// tauri-runtime-wry-2.11.0 `lib.rs:4013-4018`) and never releases them, so
/// every `with_webview` call leaks three references unless the closure does.
/// `inner()` is the WKWebView, `controller()` the WKUserContentController
/// (`manager`), `ns_window()` the NSWindow, all through the same field order.
///
/// # Safety
/// Call at most once per `PlatformWebview`, as the last use of it, and only for
/// a `PlatformWebview` that came from `with_webview` on macOS.
#[cfg(target_os = "macos")]
pub(crate) unsafe fn release_platform_webview(w: &tauri::webview::PlatformWebview) {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    for ptr in [w.inner(), w.controller(), w.ns_window()] {
        if !ptr.is_null() {
            // `from_raw` takes ownership of one +1 reference; dropping releases it.
            drop(unsafe { Retained::from_raw(ptr as *mut AnyObject) });
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn current_url_nil_safe<R: Runtime>(webview: &tauri::Webview<R>) -> Option<Url> {
    webview.url().ok()
}

/// Global `on_navigation` hook (plugin builder). Fail-closed once a webview has
/// been on the app origin (see [`app_window_may_navigate_sticky`]); a webview
/// never seen there is left to its own filters.
pub fn app_window_hook<R: Runtime>(webview: &tauri::Webview<R>, target: &Url) -> bool {
    let dev = dev_url_for(webview.config().build.dev_url.as_ref());
    let current = current_url_nil_safe(webview);
    let label = webview.label().to_string();
    let ever = {
        let mut labels = ever_app_origin_labels();
        if current.as_ref().is_some_and(|c| is_app_origin(c, dev)) && labels.len() < 4096 {
            labels.insert(label.clone());
        }
        labels.contains(&label)
    };
    let ok = app_window_may_navigate_sticky(current.as_ref(), ever, target, dev);
    if !ok {
        log_refused_navigation(target);
    }
    ok
}

fn log_refused_navigation(url: &Url) {
    let origin = origin_label(url);
    if !already_logged("navigation", &origin) {
        eprintln!(
            "[permagent-app] browser: navigation to {origin} refused (app origin or protocol)"
        );
    }
}

/// `on_navigation` handler for browser child webviews. `dev_url` is the
/// already-gated dev origin ([`dev_url_for`]) or `None`.
pub fn browser_navigation_filter(dev_url: Option<Url>) -> impl Fn(&Url) -> bool + Send + 'static {
    move |url: &Url| {
        let ok = browser_may_navigate(url, dev_url.as_ref());
        if !ok {
            log_refused_navigation(url);
        }
        ok
    }
}

/// `on_navigation` handler for sign-in popup windows.
pub fn popup_navigation_filter(dev_url: Option<Url>) -> impl Fn(&Url) -> bool + Send + 'static {
    move |url: &Url| {
        let ok = popup_may_navigate(url, dev_url.as_ref());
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
        .filter(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '/' | '|' | '[' | ']')
        })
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
        // `Webview::url()` can panic inside this IPC message callback (nil or
        // unparseable URL) and abort the app; read it nil-safely and refuse
        // when it cannot be read.
        let verdict: Result<(), (String, &'static str)> = match current_url_nil_safe(webview) {
            Some(current) => {
                let dev = dev_url_for(webview.config().build.dev_url.as_ref());
                let label = webview.label();
                let command = invoke.message.command();
                if !is_app_origin(&current, dev) {
                    Err((origin_label(&current), "not the app origin"))
                } else if !command_allowed_for_label(label, command) {
                    Err((origin_label(&current), "window command policy"))
                } else {
                    Ok(())
                }
            }
            None => Err(("unreadable".to_string(), "not the app origin")),
        };
        match verdict {
            Ok(()) => handler(invoke),
            Err((origin, reason)) => {
                let command = sanitize(invoke.message.command(), 64);
                if !already_logged(&command, &origin) {
                    eprintln!(
                        "[permagent-app] ipc refused: command={command} origin={origin} ({reason})"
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
        for s in [
            "http://tauri.localhost/",
            "https://tauri.localhost/index.html",
        ] {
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
            assert!(
                !is_app_origin(&u(s), None),
                "{s} must be refused without a dev url"
            );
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
        for bad in [
            "file:///tmp/x",
            "data:text/plain,hi",
            "tauri://localhost",
            "about:blank",
        ] {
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
        assert_eq!(
            sanitize("plugin:fs|read\n\x1b[31m evil", 64),
            "plugin:fs|read[31mevil"
        );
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
    fn float_label_has_only_its_native_preference_read() {
        assert!(command_allowed_for_label(
            "henry-float",
            "reduce_transparency"
        ));
        for inert_command_name in [
            "increase_contrast",
            "get_daemon_token",
            "spawn_pty_session",
            "make_window_transparent_cmd",
            "sensitive_action_fixture",
        ] {
            assert!(
                !command_allowed_for_label("henry-float", inert_command_name),
                "float must refuse {inert_command_name}"
            );
        }
        assert!(command_allowed_for_label(
            "henry-float-extra",
            "get_daemon_token"
        ));
    }

    #[test]
    fn other_app_window_labels_keep_the_existing_command_surface() {
        for label in ["main", "chat", "terminal-123", "browser-0"] {
            assert!(
                command_allowed_for_label(label, "get_daemon_token"),
                "{label}"
            );
            assert!(
                command_allowed_for_label(label, "reduce_transparency"),
                "{label}"
            );
        }
    }

    #[test]
    fn browsers_may_navigate_anywhere_except_the_app() {
        for s in [
            "http://example.com/",
            "https://example.com/a?b=c#d",
            "HTTPS://EXAMPLE.COM/",
            "http://localhost:3000/",
            "http://127.0.0.1:5273/",
            "https://tauri.localhost.evil.com/",
            // Subframe-typical URLs real sites use.
            "about:blank",
            "about:srcdoc",
            "blob:https://docs.google.com/3f1c2d6a-0000-0000-0000-000000000000",
            "data:text/html,<p>hi</p>",
            "javascript:void(0)",
            "ws://example.com/",
        ] {
            assert!(browser_may_navigate(&u(s), None), "{s} must be allowed");
            assert!(
                popup_may_navigate(&u(s), None),
                "{s} must be allowed (popup)"
            );
        }
    }

    #[test]
    fn browsers_may_not_navigate_to_the_app() {
        for s in [
            "tauri://localhost/index.html",
            "tauri://localhost/index.html?view=pane&kind=terminal",
            "TAURI://LOCALHOST/",
            "tauri://anything/",
            "asset://localhost/x",
            "ipc://localhost/x",
            "http://tauri.localhost/",
            "https://tauri.localhost:443/",
            "http://tauri.localhost:8080/x",
            "HTTP://TAURI.LOCALHOST/",
            "http://tauri.localhost./",
            "file:///etc/hosts",
        ] {
            assert!(!browser_may_navigate(&u(s), None), "{s} must be refused");
            assert!(
                !popup_may_navigate(&u(s), None),
                "{s} must be refused (popup)"
            );
        }
    }

    #[test]
    fn browsers_may_not_navigate_to_the_dev_origin_when_given() {
        let d = dev();
        for s in [
            "http://localhost:5273/",
            "HTTP://LOCALHOST:5273/index.html?view=pane",
        ] {
            assert!(
                !browser_may_navigate(&u(s), Some(&d)),
                "{s} must be refused"
            );
            assert!(
                !popup_may_navigate(&u(s), Some(&d)),
                "{s} must be refused (popup)"
            );
            assert!(
                browser_may_navigate(&u(s), None),
                "{s} is an ordinary site without a dev url"
            );
        }
        assert!(browser_may_navigate(&u("http://localhost:5274/"), Some(&d)));
    }

    #[test]
    fn browser_navigation_refuses_normalised_and_odd_app_forms() {
        let d = dev();
        for s in [
            "http://\u{ff54}\u{ff41}\u{ff55}\u{ff52}\u{ff49}.localhost/", // fullwidth tauri
            "http://tauri%2Elocalhost/",
            "http://tauri.localhost./",
            "tauri:localhost",
            "tauri:/localhost",
            "tauri://localhost:0/",
            "tauri://localhost./",
            "tauri://local%68ost/",
            "TAURI:localhost",
        ] {
            assert!(!browser_may_navigate(&u(s), None), "{s} must be refused");
            assert!(
                !browser_may_navigate(&u(s), Some(&d)),
                "{s} must be refused (dev)"
            );
            // None of these may count as a caller either (on Windows the
            // normalised tauri.localhost forms ARE the app).
            assert!(
                !is_app_origin(&u(s), None) || cfg!(windows),
                "{s} must not be a caller"
            );
        }
        // The IPv6 loopback is a different host from the dev `localhost`: not a
        // caller, and an ordinary navigation target.
        let v6 = u("http://[::1]:5273/");
        assert!(!is_app_origin(&v6, Some(&d)));
        assert!(browser_may_navigate(&v6, Some(&d)));
    }

    #[test]
    fn app_window_on_the_app_origin_may_only_stay_on_it() {
        let cur = u("tauri://localhost/index.html?view=chat");
        for t in [
            "tauri://localhost/index.html?view=pane&kind=terminal",
            "tauri://localhost/#/settings",
            "about:blank",
            "about:srcdoc",
            "blob:tauri://localhost/3f1c2d6a-0000-0000-0000-000000000000",
        ] {
            assert!(
                app_window_may_navigate(&cur, &u(t), None),
                "{t} must be allowed"
            );
        }
        for t in [
            "https://example.com/",
            "http://localhost:5273/",
            "tauri://evil.com/",
            "asset://localhost/x",
            "ipc://localhost/x",
            "file:///etc/hosts",
            "data:text/html,<p>hi</p>",
            "blob:https://evil.com/3f1c2d6a-0000-0000-0000-000000000000",
            "blob:null/3f1c2d6a",
            "javascript:alert(1)",
            "mailto:a@example.com",
            "about:blank#x",
            "view-source:tauri://localhost/",
        ] {
            assert!(
                !app_window_may_navigate(&cur, &u(t), None),
                "{t} must be refused"
            );
        }
    }

    #[test]
    fn app_window_rule_follows_the_dev_origin_when_given() {
        let d = dev();
        let cur = u("http://localhost:5273/");
        assert!(app_window_may_navigate(
            &cur,
            &u("http://localhost:5273/index.html?view=chat"),
            Some(&d)
        ));
        assert!(app_window_may_navigate(
            &cur,
            &u("blob:http://localhost:5273/abc"),
            Some(&d)
        ));
        assert!(!app_window_may_navigate(
            &cur,
            &u("https://example.com/"),
            Some(&d)
        ));
        // Without a dev url that page is simply a remote one: hook stays out.
        assert!(app_window_may_navigate(
            &cur,
            &u("https://example.com/"),
            None
        ));
    }

    #[test]
    fn app_window_hook_leaves_non_app_pages_to_their_own_filters() {
        for c in [
            "https://evil.com/",
            "about:blank",
            "data:text/html,x",
            "tauri://localhost.evil.com/",
            "file:///x",
        ] {
            for t in ["https://example.com/", "tauri://localhost/", "about:blank"] {
                assert!(app_window_may_navigate(&u(c), &u(t), None), "{c} -> {t}");
            }
        }
    }

    #[test]
    fn first_load_of_an_app_window_is_allowed() {
        // The first load targets the app origin whatever the (nil/pending)
        // current URL reads as.
        let t = u("tauri://localhost/index.html");
        for c in [
            "about:blank",
            "tauri://localhost/index.html",
            "tauri://localhost/",
        ] {
            assert!(app_window_may_navigate(&u(c), &t, None), "{c}");
        }
        let d = dev();
        assert!(app_window_may_navigate(
            &u("about:blank"),
            &u("http://localhost:5273/"),
            Some(&d)
        ));
    }

    /// Source guard: the handler must stay wrapped, otherwise the whole file
    /// is dead code. Needles are assembled so they do not match this test.
    #[test]
    fn once_app_origin_the_target_rule_applies_whatever_the_current_url() {
        let app_target = u("tauri://localhost/index.html");
        let remote = u("https://example.com/");
        // Never seen on the app: left to its own filters, even if unreadable.
        assert!(app_window_may_navigate_sticky(None, false, &remote, None));
        assert!(app_window_may_navigate_sticky(
            Some(&u("about:blank")),
            false,
            &remote,
            None
        ));
        // Seen on the app before: unreadable, top-level about:blank and an app
        // blob: page all keep the restriction.
        for cur in [
            None,
            Some(u("about:blank")),
            Some(u("blob:tauri://localhost/abc")),
            Some(u("https://evil.com/")),
        ] {
            assert!(
                !app_window_may_navigate_sticky(cur.as_ref(), true, &remote, None),
                "{cur:?}"
            );
            assert!(!app_window_may_navigate_sticky(
                cur.as_ref(),
                true,
                &u("tauri.localhost://x/"),
                None
            ));
            assert!(
                app_window_may_navigate_sticky(cur.as_ref(), true, &app_target, None),
                "{cur:?}"
            );
            assert!(app_window_may_navigate_sticky(
                cur.as_ref(),
                true,
                &u("about:blank"),
                None
            ));
        }
        // Currently on the app origin counts as "ever" even if the flag is unset.
        assert!(!app_window_may_navigate_sticky(
            Some(&u("tauri://localhost/")),
            false,
            &remote,
            None
        ));
        // Dev origin.
        let d = dev();
        assert!(!app_window_may_navigate_sticky(
            None,
            true,
            &remote,
            Some(&d)
        ));
        assert!(app_window_may_navigate_sticky(
            None,
            true,
            &u("http://localhost:5273/x"),
            Some(&d)
        ));
    }

    /// The Allow response to a new-window request makes wry build a bare WKWebView from the
    /// opener's configuration, sharing its scripts and `ipc` handler, so its
    /// messages arrive under the opener's label and the guard would accept the
    /// opener's app-origin URL. Nothing here may return it, and only the
    /// browser's child webview installs `on_new_window`; main/chat/pane
    /// windows (config / JS-created, no Rust builder) install none, so WebKit
    /// creates no new webview for them.
    #[test]
    fn no_new_window_allow_and_no_app_window_on_new_window() {
        let allow = concat!("NewWindowResponse", "::Allow");
        let hook = concat!(".on_new_", "window(");
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).expect("read src dir") {
                let path = entry.expect("dir entry").path();
                if path.is_dir() {
                    walk(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        let mut files = Vec::new();
        walk(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        assert!(
            files.len() >= 10,
            "source walk found only {} files",
            files.len()
        );
        let mut browser_hooks = 0;
        for path in &files {
            let src = std::fs::read_to_string(path).expect("read source");
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("?");
            assert!(
                !src.contains(allow),
                "{name} must never return the new-window Allow response"
            );
            if name == "browser.rs" {
                browser_hooks += src.matches(hook).count();
            } else {
                assert!(
                    !src.contains(hook),
                    "{name}: app windows must install no on_new_window"
                );
            }
        }
        assert_eq!(browser_hooks, 1);
    }

    #[test]
    fn main_installs_the_app_window_navigation_hook() {
        let main = include_str!("main.rs");
        assert!(
            main.contains(concat!("ipc_origin::", "app_window_hook(")),
            "main.rs must install the global app-window navigation hook"
        );
    }

    #[test]
    fn main_wraps_the_handler_in_the_guard() {
        let main = include_str!("main.rs");
        assert!(
            main.contains(concat!("ipc_origin::", "guard(tauri::generate_handler![")),
            "main.rs must wrap generate_handler! in ipc_origin::guard"
        );
    }
}
