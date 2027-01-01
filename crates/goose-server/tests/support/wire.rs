//! Labelled real exchanges for the phone's tests to read, written to the folder
//! `PMG_WIRE_SAMPLES` names. Without it nothing is written.

use std::path::Path;
use std::sync::Mutex;

use axum::http::HeaderMap;
use serde_json::{json, Map, Value};

/// Value -> what a sample says instead: the repository is public.
static HIDDEN: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// One request and its answer, as sent.
#[derive(Clone)]
pub struct Exchange {
    pub method: String,
    pub path: String,
    pub request_headers: Vec<(String, String)>,
    pub request_body: Vec<u8>,
    pub status: u16,
    pub response_headers: HeaderMap,
    pub response_body: String,
}

pub fn hide(value: &str, instead: &str) {
    if !value.is_empty() {
        let mut hidden = HIDDEN.lock().unwrap();
        hidden.push((value.to_string(), instead.to_string()));
    }
}

/// A temporary folder, under both of the names macOS gives it.
pub fn hide_folder(path: &Path) {
    if let Ok(real) = path.canonicalize() {
        hide(&real.to_string_lossy(), "/tmp/work");
    }
    hide(&path.to_string_lossy(), "/tmp/work");
}

/// What must never be in a sample, whatever else was hidden.
fn private() -> Vec<(String, String)> {
    let mut list = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        list.push((home, "/Users/owner".to_string()));
    }
    let host = std::process::Command::new("/bin/hostname").output();
    if let Ok(host) = host {
        let host = String::from_utf8_lossy(&host.stdout).trim().to_string();
        let short = host.split('.').next().unwrap_or_default().to_string();
        for name in [host, short] {
            list.push((name, "owners-mac".to_string()));
        }
    }
    if let Ok(user) = std::env::var("USER") {
        list.push((user, "owner".to_string()));
    }
    list.retain(|(value, _)| value.len() > 2);
    list
}

fn scrub(text: &str) -> String {
    let mut hidden = HIDDEN.lock().unwrap().clone();
    // The longest first: a folder's real name contains its other one.
    hidden.sort_by_key(|(value, _)| std::cmp::Reverse(value.len()));
    hidden.extend(private());
    hidden
        .iter()
        .fold(text.to_string(), |text, (value, instead)| {
            text.replace(value, instead)
        })
}

fn headers<'a>(all: impl Iterator<Item = (&'a str, &'a str)>) -> Map<String, Value> {
    all.filter(|(name, _)| {
        name.starts_with("x-permagent-")
            || matches!(*name, "content-type" | "www-authenticate" | "authorization")
    })
    .map(|(name, value)| {
        let value = value.strip_prefix("Bearer ").unwrap_or(value);
        (name.to_string(), Value::String(scrub(value)))
    })
    .collect()
}

fn sample(label: &str, exchange: &Exchange) -> Value {
    let body = String::from_utf8_lossy(&exchange.request_body);
    let request = headers(
        exchange
            .request_headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str())),
    );
    let response = headers(
        exchange
            .response_headers
            .iter()
            .filter_map(|(name, value)| Some((name.as_str(), value.to_str().ok()?))),
    );
    json!({
        "label": label,
        "request": {
            "method": exchange.method,
            "path": scrub(&exchange.path),
            "headers": request,
            "body": (!body.is_empty()).then(|| scrub(&body)),
        },
        "response": {
            "status": exchange.status,
            "headers": response,
            "body": scrub(&exchange.response_body),
        },
    })
}

/// Record one exchange under its label.
pub fn label(label: &str, exchange: &Exchange) {
    let Some(dir) = std::env::var_os("PMG_WIRE_SAMPLES") else {
        return;
    };
    let text = serde_json::to_string_pretty(&sample(label, exchange)).unwrap() + "\n";
    for (value, _) in private() {
        assert!(!text.contains(&value), "{label} names this machine");
    }
    let dir = Path::new(&dir);
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join(format!("{label}.json")), text).unwrap();
}
