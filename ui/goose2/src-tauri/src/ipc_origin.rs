//! Origin guard for `goose2`'s `#[tauri::command]` surface.
//!
//! Mirrors `ui/desktop/src-tauri/src/ipc_origin.rs`: Tauri exposes
//! `window.__TAURI_INTERNALS__` to every webview regardless of the URL it
//! loads and does not enforce caller origin on app commands without an ACL
//! manifest. [`guard`] wraps `tauri::generate_handler![..]` so every app
//! command is rejected unless the calling webview's current URL is the app's
//! own origin, and [`app_window_hook`] prevents any `goose2` webview from
//! navigating away to a remote origin (external links use `plugin-opener`).

use std::collections::HashSet;
use std::sync::Mutex;

use tauri::ipc::Invoke;
use tauri::{Manager, Runtime, Url};

/// Fixed rejection string: never echoes caller URL, command, or reason.
pub const REJECTION: &str = "This page is not allowed to call application commands.";

const MAX_LOGGED_PAIRS: usize = 256;

/// True only when `url` is the application's own origin:
///   * packaged macOS/Linux: `tauri://localhost` (no port, no userinfo);
///   * packaged Windows (`cfg!(windows)`): `http(s)://tauri.localhost` (no port, no userinfo);
///   * debug dev server (`dev_url` is `Some`): exact scheme, host, and port match.
pub fn is_app_origin(url: &Url, dev_url: Option<&Url>) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };

    if url.scheme() == "tauri" && url.port().is_none() && host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if cfg!(windows)
        && matches!(url.scheme(), "http" | "https")
        && url.port().is_none()
        && host.eq_ignore_ascii_case("tauri.localhost")
    {
        return true;
    }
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

/// Dev-server origin to accept, or `None` outside debug dev runs.
pub fn dev_url_for(configured: Option<&Url>) -> Option<&Url> {
    if cfg!(debug_assertions) && tauri::is_dev() {
        configured
    } else {
        None
    }
}

/// Navigation targets permitted for `goose2` app windows: the app's own origin,
/// `about:blank` / `about:srcdoc`, or a `blob:` URL owned by the app origin.
pub fn app_window_target_allowed(target: &Url, dev_url: Option<&Url>) -> bool {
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

/// Read the webview's current URL without ever panicking or hanging.
///
/// `wry 0.54` unconditionally unwraps `WKWebView.URL` on macOS, which panics
/// when `URL` is `nil` (for example during initial load or transient blank
/// state) and can abort the app or poison `tauri-runtime-wry`'s dispatcher.
/// Read `-[WKWebView URL]` directly through `with_webview` under
/// `objc2::exception::catch` with a bounded wait; `None` = unreadable (fail
/// closed).
#[cfg(target_os = "macos")]
pub fn current_url_nil_safe<R: Runtime>(webview: &tauri::Webview<R>) -> Option<Url> {
    let (tx, rx) = std::sync::mpsc::channel::<Option<String>>();
    webview
        .with_webview(move |w| {
            let read = objc2::exception::catch(std::panic::AssertUnwindSafe(|| unsafe {
                use objc2::msg_send;
                use objc2::runtime::AnyObject;
                use objc2_foundation::NSString;
                let wk: *mut AnyObject = w.inner().cast::<AnyObject>();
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
        })
        .ok()?;
    let text = rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .ok()
        .flatten()?;
    Url::parse(&text).ok()
}

#[cfg(not(target_os = "macos"))]
pub fn current_url_nil_safe<R: Runtime>(webview: &tauri::Webview<R>) -> Option<Url> {
    webview.url().ok()
}

/// Global `on_navigation` hook for `goose2`.
///
/// Unlike `ui/desktop`, `goose2` hosts no third-party in-app browser webviews
/// (external links open via `tauri-plugin-opener`), so every webview is an app
/// window and must unconditionally reject non-app navigation targets. Because
/// this checks `target` directly without calling `webview.url()`, it is also
/// nil-safe during the initial load on macOS.
pub fn app_window_hook<R: Runtime>(webview: &tauri::Webview<R>, target: &Url) -> bool {
    let dev = dev_url_for(webview.config().build.dev_url.as_ref());
    let ok = app_window_target_allowed(target, dev);
    if !ok {
        let origin = origin_label(target);
        if !already_logged("navigation", &origin) {
            log::warn!("ipc_origin: refused navigation to {origin}");
        }
    }
    ok
}

pub fn origin_label(url: &Url) -> String {
    let host = url.host_str().unwrap_or("");
    sanitize(&format!("{}://{}", url.scheme(), host), 80)
}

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
        return true;
    }
    !set.insert(key)
}

/// Wrap `tauri::generate_handler![..]` so only app-origin callers may invoke
/// application commands. Fails closed if the webview URL is nil or unreadable.
pub fn guard<R, F>(handler: F) -> impl Fn(Invoke<R>) -> bool + Send + Sync + 'static
where
    R: Runtime,
    F: Fn(Invoke<R>) -> bool + Send + Sync + 'static,
{
    move |invoke: Invoke<R>| {
        let webview = invoke.message.webview_ref();
        let verdict: Result<(), String> = match current_url_nil_safe(webview) {
            Some(current) => {
                let dev = dev_url_for(webview.config().build.dev_url.as_ref());
                if is_app_origin(&current, dev) {
                    Ok(())
                } else {
                    Err(origin_label(&current))
                }
            }
            None => Err("unreadable".to_string()),
        };
        match verdict {
            Ok(()) => handler(invoke),
            Err(origin) => {
                let command = sanitize(invoke.message.command(), 64);
                if !already_logged(&command, &origin) {
                    log::warn!("ipc_origin: refused command={command} origin={origin}");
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

    #[test]
    fn packaged_origin_accepted_and_lookalikes_refused() {
        assert!(is_app_origin(&u("tauri://localhost/"), None));
        assert!(is_app_origin(&u("TAURI://LOCALHOST/index.html"), None));
        for bad in [
            "tauri://localhost:8080/",
            "tauri://localhost.evil.com/",
            "tauri://tauri.localhost/",
            "tauri://user@localhost/",
            "tauri://user:pw@localhost/",
            "https://example.com/",
            "file:///etc/hosts",
            "about:blank",
            "about:srcdoc",
            "data:text/html,hi",
            "blob:tauri://localhost/abc",
            "javascript:alert(1)",
            "ws://localhost:1520/",
        ] {
            assert!(!is_app_origin(&u(bad), None), "{bad} must be refused");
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
        for bad in [
            "http://tauri.localhost.evil.com/",
            "http://evil.tauri.localhost/",
            "http://tauri.localhost:8080/",
            "http://tauri.localhost@evil.com/",
        ] {
            assert!(!is_app_origin(&u(bad), None), "{bad} must be refused");
        }
    }

    #[test]
    fn dev_origin_requires_exact_match() {
        let dev = u("http://localhost:1520");
        assert!(is_app_origin(&u("http://localhost:1520/app"), Some(&dev)));
        assert!(!is_app_origin(&u("http://localhost:1520/app"), None));
        assert!(!is_app_origin(&u("http://127.0.0.1:1520/"), Some(&dev)));
        assert!(!is_app_origin(&u("http://[::1]:1520/"), Some(&dev)));
        assert!(!is_app_origin(&u("http://localhost:1521/"), Some(&dev)));
        assert!(!is_app_origin(&u("https://localhost:1520/"), Some(&dev)));
        assert!(!is_app_origin(
            &u("http://user@localhost:1520/"),
            Some(&dev)
        ));
    }

    #[test]
    fn app_window_targets_fail_closed_for_remote_and_opaque_urls() {
        let dev = u("http://localhost:1520");
        for allowed in [
            "tauri://localhost/index.html",
            "tauri://localhost/#/settings",
            "about:blank",
            "about:srcdoc",
            "blob:tauri://localhost/3f1c2d6a-0000-0000-0000-000000000000",
        ] {
            assert!(
                app_window_target_allowed(&u(allowed), None),
                "{allowed} must be allowed"
            );
        }
        assert!(app_window_target_allowed(
            &u("http://localhost:1520/index.html"),
            Some(&dev)
        ));
        assert!(app_window_target_allowed(
            &u("blob:http://localhost:1520/abc"),
            Some(&dev)
        ));
        for refused in [
            "https://example.com/",
            "http://localhost:1520/",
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
                !app_window_target_allowed(&u(refused), None),
                "{refused} must be refused"
            );
        }
    }

    #[test]
    fn origin_label_sanitize_dedup_and_rejection_are_safe() {
        let label = origin_label(&u("https://user:pw@Example.com:8443/path?secret=1#frag"));
        assert_eq!(label, "https://example.com");
        assert!(!REJECTION.contains("://"));
        assert_eq!(
            sanitize("plugin:fs|read\n\x1b[31m evil", 64),
            "plugin:fs|read[31mevil"
        );
        assert_eq!(sanitize(&"a".repeat(500), 64).len(), 64);
        assert!(!already_logged("goose2_unit_cmd", "https://a.example"));
        assert!(already_logged("goose2_unit_cmd", "https://a.example"));
        assert!(!already_logged("goose2_unit_cmd", "https://b.example"));
    }

    #[test]
    fn lib_rs_wires_ipc_origin_guard_and_navigation_hook() {
        let lib_rs = include_str!("lib.rs");
        assert!(
            lib_rs.contains("ipc_origin::guard(tauri::generate_handler!["),
            "lib.rs must wrap generate_handler! in ipc_origin::guard"
        );
        assert!(
            lib_rs.contains(".on_navigation(ipc_origin::app_window_hook)"),
            "lib.rs must install ipc_origin::app_window_hook"
        );
    }
}
