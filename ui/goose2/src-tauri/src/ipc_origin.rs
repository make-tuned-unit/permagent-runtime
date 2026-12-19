//! Origin guard for `goose2`'s `#[tauri::command]` surface.
//!
//! Mirrors `ui/desktop/src-tauri/src/ipc_origin.rs`: Tauri exposes
//! `window.__TAURI_INTERNALS__` to every webview regardless of the URL it
//! loads and does not enforce caller origin on app commands without an ACL
//! manifest. [`guard`] wraps `tauri::generate_handler![..]` so every app
//! command is rejected unless the calling webview's current URL is the app's
//! own origin, and [`app_window_hook`] prevents an app-origin window from
//! navigating away to a remote origin.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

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

/// Sticky navigation rule for app-origin webviews: once a webview has been on
/// the app origin, it may only navigate to the app origin, `about:blank`,
/// `about:srcdoc`, or a `blob:` URL owned by the app origin.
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
    app_window_target_allowed(target, dev_url)
}

fn ever_app_origin_labels() -> std::sync::MutexGuard<'static, HashSet<String>> {
    static SET: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    match SET.get_or_init(|| Mutex::new(HashSet::new())).lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Global `on_navigation` hook for the Tauri builder.
pub fn app_window_hook<R: Runtime>(webview: &tauri::Webview<R>, target: &Url) -> bool {
    let dev = dev_url_for(webview.config().build.dev_url.as_ref());
    let current = webview.url().ok();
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
/// application commands. Fails closed if the webview URL cannot be read.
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
            "tauri://user@localhost/",
            "https://example.com/",
            "file:///etc/hosts",
            "about:blank",
            "data:text/html,hi",
            "blob:tauri://localhost/abc",
        ] {
            assert!(!is_app_origin(&u(bad), None), "{bad} must be refused");
        }
    }

    #[test]
    fn dev_origin_requires_exact_match() {
        let dev = u("http://localhost:5173");
        assert!(is_app_origin(&u("http://localhost:5173/app"), Some(&dev)));
        assert!(!is_app_origin(&u("http://localhost:5173/app"), None));
        assert!(!is_app_origin(&u("http://127.0.0.1:5173/"), Some(&dev)));
        assert!(!is_app_origin(&u("http://localhost:5174/"), Some(&dev)));
        assert!(!is_app_origin(&u("https://localhost:5173/"), Some(&dev)));
    }

    #[test]
    fn app_window_sticky_navigation_refuses_remote_targets() {
        let cur = u("tauri://localhost/index.html");
        assert!(app_window_may_navigate_sticky(
            Some(&cur),
            false,
            &u("tauri://localhost/#/settings"),
            None
        ));
        assert!(app_window_may_navigate_sticky(
            Some(&cur),
            false,
            &u("about:blank"),
            None
        ));
        assert!(!app_window_may_navigate_sticky(
            Some(&cur),
            false,
            &u("https://example.com/"),
            None
        ));
        // Sticky once seen on app origin even if current URL is later unreadable.
        assert!(!app_window_may_navigate_sticky(
            None,
            true,
            &u("https://example.com/"),
            None
        ));
    }

    #[test]
    fn origin_label_and_rejection_leak_nothing() {
        let label = origin_label(&u("https://user:pw@Example.com:8443/path?secret=1#frag"));
        assert_eq!(label, "https://example.com");
        assert!(!REJECTION.contains("://"));
    }
}
