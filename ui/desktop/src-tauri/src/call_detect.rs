//! # Call detection: the Rust-to-UI contract (2026-11-19)
//!
//! Authoritative copy lives as the module doc of `ui/desktop/src-tauri/src/call_detect.rs` (branch `feat/meetings-d1-rust-20261119`); this file is the same text. Companion to `MEETINGS_CALL_DETECTION_TECH_2026-11-18.md` (tech) and `MEETINGS_CALL_DETECTION_DESIGN_2026-11-18.md` (design). Covers nodes D1a (in-app tab capture signal), the "never" list, and D2 (calendar now). The other-app watcher (D1b) and the menu bar (D1d) are not in this contract.
//!
//! ## Rules
//!
//! 1. Nothing here starts, stops or pauses a recording. The module does not call the recorder. Detection produces facts; the UI's Decider turns them into an offer; the recorder starts only from the Start popover.
//! 2. Events carry no URL, no title and no host. The UI joins the tab's host and title itself, from the browser tab state it already has (`browser_page_load` and `browser_title_changed` events, keyed by `webview_id = "browser-<tabId>"`). Delivery safety is the ACL (`capabilities/default.json` has no `remote` block, so a third-party tab cannot `listen`), and the payload is the second line of defence: a page that did receive it would learn only that tab N is capturing.
//! 3. All events are plain `app.emit` (global). Never `emit_to`, never `emit_filter` (tech 1.5: it regressed popup delivery).
//! 4. Rust reads the WebKit capture state once a second per in-app tab (`browser-<digits>` only; popups and detached pane windows are not tabs). Rust debounces and applies the 8 s tab grace. The UI's own 2 s wait before an offer is measured from `sinceMs`.
//!
//! ## Events (Rust to UI)
//!
//! ```text
//! call_signal
//!   { tabId: number,                       // n of the webview label "browser-<n>"
//!     mic:    "off" | "active" | "muted",
//!     camera: "off" | "active" | "muted",
//!     sinceMs: number }                    // unix epoch ms the capture session began
//! ```
//!
//! Emitted when a tab's debounced capture state first becomes non-off (session start), and again on every later change of `mic` or `camera` within the same session (active to muted, camera joins, and so on). Never emitted on a plain poll with no change. `sinceMs` is constant for the whole session (the first poll that saw the state that then held for 2 polls), so `(tabId, sinceMs)` is the key for "this call in this tab": use it for dismissals. `muted` counts as in the call. A change to `off`/`off` is NOT emitted as `call_signal`; it starts the grace and ends in `call_signal_cleared`.
//!
//! ```text
//! call_signal_cleared
//!   { tabId: number,
//!     reason: "ended" | "closed" | "gone" }
//! ```
//!
//! Emitted once per session, only for a tab that had emitted `call_signal`.
//!
//! - `ended`: the tab is alive and both `mic` and `camera` have been `off` for the 8 s grace (a hard reload of the call page is covered by it). The grace has already elapsed: the UI may show `call-over` at once.
//! - `closed`: the OWNER closed the tab (the `close_browser` command with `owner: true`). Emitted immediately, no grace. This is the only reason that may start the 8 s end countdown ("The call tab was closed...").
//! - `gone`: the tab vanished any other way: a programmatic `close_browser` (`owner` omitted or false: OAuth completion, a dead download tab, an expired navigation), `reap_orphan_browsers` after a shell reload, a pane window teardown, or the poller finding the webview missing on two consecutive polls. Emitted immediately (the poller's only after the second missed poll). It must NEVER start the countdown. Treat it as "off the microphone since the event", and show `call-over` after the UI's own 8 s grace.
//!
//! After `call_signal_cleared` a later capture in the same tab begins a new session with a new `sinceMs`.
//!
//! There is no event for the calendar and none for the never list: both are commands the UI calls when it needs them.
//!
//! ## Commands (UI to Rust, all behind `ipc_origin::guard`)
//!
//! JS argument names are camelCase.
//!
//! ```text
//! call_detect_state()
//!   -> { captureApi: "unknown" | "available" | "unsupported",
//!        tabs: [ { tabId, mic, camera, sinceMs, dismissed: boolean } ] }
//! ```
//! The snapshot after a shell reload or a late mount. `tabs` lists every tab with an open session, including one inside its grace (then `mic` and `camera` are both `off`). `dismissed` is true after `call_detect_decline` with scope `once` for that session. `captureApi` is `unsupported` when the web view does not answer `microphoneCaptureState` (macOS before 12), `unknown` before the first read.
//!
//! ```text
//! call_detect_decline({ scope: "once",  tabId })            -> NeverEntry[]
//! call_detect_decline({ scope: "never", host })             -> NeverEntry[]
//! call_detect_decline({ scope: "never", bundleId })         -> NeverEntry[]
//! ```
//! `once`: marks the tab's open session dismissed in Rust memory (cleared with the session); the returned list is unchanged. Exactly one of `tabId`, `host`, `bundleId` per call, matching the scope. `never` with `host` stores `{kind:"host"}`, with `bundleId` stores `{kind:"app"}`; the list is persisted. Invalid input rejects with a plain sentence (host not a bare hostname, bundle id with odd characters, list full at 500).
//!
//! ```text
//! call_detect_never_list()                          -> NeverEntry[]
//! call_detect_never_remove({ kind, id })            -> NeverEntry[]     // kind: "host" | "app"
//! NeverEntry = { kind: "host" | "app", id: string, addedMs: number }
//! ```
//! Persisted in the app data dir as `call_detect_never.json`. Matching rule the UI applies: a `host` entry matches the tab's host if they are equal or the tab's host ends with `"." + id` (so `zoom.us` covers `us02web.zoom.us`); an `app` entry matches a bundle id exactly. Hosts are lower-case, no scheme, port or trailing dot. Rust does not know a tab's host, so the UI checks the list; Rust still emits `call_signal` for never-listed tabs and the UI suppresses glyph and offer.
//!
//! ```text
//! calendar_now()  -> CalendarNow | null
//! CalendarNow = { eventId: string,
//!                 title: string,
//!                 startsAtMs: number,
//!                 endsAtMs: number,
//!                 attendees: [ { name: string, email?: string } ],   // the owner excluded, at most 50
//!                 callLink?: string,        // https URL of a known call host
//!                 callHost?: string }       // e.g. "meet.google.com"
//! ```
//! The calendar event whose start is from 10 minutes ago to 2 minutes from now (a late joiner still gets it; the closest start wins, a declined or all-day event is skipped). Never prompts for calendar access: when access is not already full it returns `null`, as it does when nothing matches or EventKit fails. The UI calls it at most once a minute and when an offer is built. Notes are never returned; only the extracted link.
//!
//! ## What the UI must look up itself
//!
//! - The tab's title and host: from the existing browser tab state (`browser_page_load`, `browser_title_changed`), never from these events. `webview_id` there is `"browser-" + tabId`.
//! - Whether the host is a known call host, a probable call, or a capturing page that is not a call (tech 1.4) and the 2 s wait: the Decider (`callDetect.ts`).
//! - The master switch ("Offer to take notes when a call starts") and what is bound to a running meeting.
//! - Everything that decides what a surface says. Rust has no opinion.
//!
//! ## Not in this contract
//!
//! `call_signal_apps` (other apps, D1b) and the menu bar state (D1d) come with their own nodes. If this file changes after it was handed over, the author says so in the node report.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Event names (the contract above).
pub const EVENT_SIGNAL: &str = "call_signal";
pub const EVENT_CLEARED: &str = "call_signal_cleared";

/// One poll per second (tech 1.3 option B).
const POLL_INTERVAL: Duration = Duration::from_millis(1000);
/// How long one `with_webview` hop may take before this read counts as unknown.
const READ_TIMEOUT: Duration = Duration::from_millis(500);
/// A tick that has already spent this long reading stops reading further tabs
/// (their state is simply held until the next tick).
const TICK_READ_BUDGET: Duration = Duration::from_millis(1500);
/// A new raw capture state must be seen on this many consecutive polls before
/// it is believed.
pub const DEBOUNCE_POLLS: u32 = 2;
/// A tab with a session that stays off the microphone and camera this long
/// (from the first poll that saw it off) emits `call_signal_cleared` / `ended`.
pub const GRACE_MS: i64 = 8_000;

const NEVER_FILE: &str = "call_detect_never.json";
const MAX_NEVER: usize = 500;

// ---------------------------------------------------------------------------
// Pure model: capture states, the per-tab tracker
// ---------------------------------------------------------------------------

/// `WKMediaCaptureState`: none = 0, active = 1, muted = 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Capture {
    Off,
    Active,
    Muted,
}

impl Capture {
    pub fn from_raw(raw: isize) -> Capture {
        match raw {
            1 => Capture::Active,
            2 => Capture::Muted,
            _ => Capture::Off,
        }
    }
}

/// `(microphone, camera)`.
pub type Pair = (Capture, Capture);
const IDLE: Pair = (Capture::Off, Capture::Off);

/// Why a session ended (`call_signal_cleared.reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Reason {
    /// Off the microphone and camera for the grace, tab still alive.
    Ended,
    /// The owner closed the tab: `close_browser` with `owner: true`. A programmatic
    /// `close_browser` (no `owner`) is `Gone`.
    Closed,
    /// The tab vanished any other way (programmatic close, reap, pane teardown, the
    /// poller saw it missing on two consecutive polls).
    Gone,
}

/// What the tracker decided; `emit_transitions` turns these into events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transition {
    Signal {
        tab: u32,
        mic: Capture,
        camera: Capture,
        since_ms: i64,
    },
    Cleared {
        tab: u32,
        reason: Reason,
    },
}

#[derive(Debug, Clone, Copy)]
struct Pending {
    raw: Pair,
    count: u32,
    first_ms: i64,
}

#[derive(Debug)]
struct Tab {
    /// The debounced state. `IDLE` until a state has held for `DEBOUNCE_POLLS`.
    committed: Pair,
    pending: Option<Pending>,
    /// Set while a session is open (a `call_signal` was emitted).
    session_since: Option<i64>,
    /// While a session is open and the committed state is idle: when the first
    /// idle poll was seen.
    idle_since: Option<i64>,
    dismissed: bool,
}

impl Tab {
    fn new() -> Tab {
        Tab {
            committed: IDLE,
            pending: None,
            session_since: None,
            idle_since: None,
            dismissed: false,
        }
    }
}

/// Per-tab debounce, grace and session bookkeeping. No clocks, no I/O: the
/// caller passes `now_ms`, so every rule is testable.
#[derive(Debug, Default)]
pub struct Tracker {
    tabs: BTreeMap<u32, Tab>,
    /// Tabs closed by a command. Tab ids never repeat (browser.rs
    /// `WEBVIEW_COUNTER`), so a late read of a closed tab is ignored for good.
    removed: BTreeSet<u32>,
    /// Tracked tabs that were missing from the live list on the previous poll.
    /// A tab is `gone` only on its second consecutive miss, so an owner close
    /// (`tab_closed(Closed)`) that lands between the two always wins.
    missing: BTreeSet<u32>,
}

impl Tracker {
    pub fn new() -> Tracker {
        Tracker::default()
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    /// Feed one poll's raw reading of one tab. `None` (could not read) holds
    /// everything as it is.
    fn observe(&mut self, now_ms: i64, tab: u32, raw: Option<Pair>) -> Option<Transition> {
        if self.removed.contains(&tab) {
            return None;
        }
        let raw = raw?;
        let entry = self.tabs.entry(tab).or_insert_with(Tab::new);
        if raw == entry.committed {
            entry.pending = None;
            return None;
        }
        let pending = match entry.pending {
            Some(p) if p.raw == raw => Pending {
                count: p.count + 1,
                ..p
            },
            _ => Pending {
                raw,
                count: 1,
                first_ms: now_ms,
            },
        };
        if pending.count < DEBOUNCE_POLLS {
            entry.pending = Some(pending);
            return None;
        }
        entry.pending = None;
        entry.committed = raw;
        if raw == IDLE {
            if entry.session_since.is_some() {
                entry.idle_since = Some(pending.first_ms);
            }
            return None;
        }
        entry.idle_since = None;
        let since_ms = match entry.session_since {
            Some(s) => s,
            None => {
                entry.session_since = Some(pending.first_ms);
                entry.dismissed = false;
                pending.first_ms
            }
        };
        Some(Transition::Signal {
            tab,
            mic: raw.0,
            camera: raw.1,
            since_ms,
        })
    }

    /// Sessions whose grace has run out.
    fn expire(&mut self, now_ms: i64) -> Vec<Transition> {
        let mut out = Vec::new();
        for (tab, t) in self.tabs.iter_mut() {
            if let (Some(idle), Some(_)) = (t.idle_since, t.session_since) {
                if now_ms - idle >= GRACE_MS {
                    t.session_since = None;
                    t.idle_since = None;
                    t.dismissed = false;
                    out.push(Transition::Cleared {
                        tab: *tab,
                        reason: Reason::Ended,
                    });
                }
            }
        }
        out
    }

    /// Tabs the tracker knows that are no longer live. A tab must be missing on
    /// two consecutive polls before it is `gone`: the first miss only marks it.
    fn reconcile(&mut self, live: &[u32]) -> Vec<Transition> {
        self.missing
            .retain(|t| !live.contains(t) && self.tabs.contains_key(t));
        let absent: Vec<u32> = self
            .tabs
            .keys()
            .copied()
            .filter(|t| !live.contains(t))
            .collect();
        let mut out = Vec::new();
        for tab in absent {
            if self.missing.contains(&tab) {
                if let Some(t) = self.tab_removed(tab, Reason::Gone, false) {
                    out.push(t);
                }
            } else {
                self.missing.insert(tab);
            }
        }
        out
    }

    /// A tab went away. `tombstone` is true when a command closed it (so a read
    /// that was already in flight cannot resurrect it). Returns the clearing
    /// transition when the tab had an open session.
    pub fn tab_removed(&mut self, tab: u32, reason: Reason, tombstone: bool) -> Option<Transition> {
        if tombstone {
            self.removed.insert(tab);
        }
        self.missing.remove(&tab);
        let state = self.tabs.remove(&tab)?;
        state
            .session_since
            .map(|_| Transition::Cleared { tab, reason })
    }

    /// One poll: observations first, then tabs that vanished, then expired graces.
    pub fn apply(
        &mut self,
        now_ms: i64,
        reads: &[(u32, Option<Pair>)],
        live: &[u32],
    ) -> Vec<Transition> {
        let mut out = Vec::new();
        for (tab, raw) in reads {
            if !live.contains(tab) {
                continue;
            }
            if let Some(t) = self.observe(now_ms, *tab, *raw) {
                out.push(t);
            }
        }
        out.extend(self.reconcile(live));
        out.extend(self.expire(now_ms));
        out
    }

    /// Mark the tab's open session dismissed. False when it has none.
    pub fn decline_once(&mut self, tab: u32) -> bool {
        match self.tabs.get_mut(&tab) {
            Some(t) if t.session_since.is_some() => {
                t.dismissed = true;
                true
            }
            _ => false,
        }
    }

    pub fn snapshot(&self) -> Vec<TabSnapshot> {
        self.tabs
            .iter()
            .filter_map(|(tab, t)| {
                t.session_since.map(|since_ms| TabSnapshot {
                    tab_id: *tab,
                    mic: t.committed.0,
                    camera: t.committed.1,
                    since_ms,
                    dismissed: t.dismissed,
                })
            })
            .collect()
    }
}

/// Reads one tab's capture state. `None` = unknown (not readable now).
pub trait CaptureReader {
    fn read(&self, tab: u32) -> Option<Pair>;
}

/// Read every live tab, stopping early when `over_budget` says so.
pub fn read_all(
    reader: &dyn CaptureReader,
    live: &[u32],
    mut over_budget: impl FnMut() -> bool,
) -> Vec<(u32, Option<Pair>)> {
    let mut out = Vec::with_capacity(live.len());
    for &tab in live {
        if over_budget() {
            break;
        }
        out.push((tab, reader.read(tab)));
    }
    out
}

/// `browser-<n>` (a child tab, never a popup or a pane window) to `n`.
pub fn tab_id_from_label(label: &str) -> Option<u32> {
    if !crate::browser::is_child_browser_label(label) {
        return None;
    }
    label.strip_prefix("browser-")?.parse().ok()
}

pub fn label_for_tab(tab: u32) -> String {
    format!("browser-{tab}")
}

// ---------------------------------------------------------------------------
// Event payloads. EXACTLY these fields: no URL, no title, no host (contract rule 2).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CallSignalPayload {
    pub tab_id: u32,
    pub mic: Capture,
    pub camera: Capture,
    pub since_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CallSignalClearedPayload {
    pub tab_id: u32,
    pub reason: Reason,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TabSnapshot {
    pub tab_id: u32,
    pub mic: Capture,
    pub camera: Capture,
    pub since_ms: i64,
    pub dismissed: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateSnapshot {
    pub capture_api: &'static str,
    pub tabs: Vec<TabSnapshot>,
}

// ---------------------------------------------------------------------------
// The never list
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NeverKind {
    Host,
    App,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NeverEntry {
    pub kind: NeverKind,
    pub id: String,
    pub added_ms: i64,
}

#[derive(Serialize, Deserialize)]
struct NeverFile {
    version: u32,
    entries: Vec<NeverEntry>,
}

/// A bare, lower-case hostname (no scheme, port, path, userinfo or trailing
/// dot); ASCII labels only (the UI passes the punycode form a URL parser gives).
pub fn normalize_host(raw: &str) -> Option<String> {
    let host = raw.trim().to_ascii_lowercase();
    let host = host.strip_suffix('.').unwrap_or(&host);
    if host.is_empty() || host.len() > 253 {
        return None;
    }
    for label in host.split('.') {
        let bytes = label.as_bytes();
        if bytes.is_empty() || bytes.len() > 63 {
            return None;
        }
        if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
            return None;
        }
        if !bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        {
            return None;
        }
    }
    Some(host.to_string())
}

/// A macOS bundle id: letters, digits, `.`, `-`, `_`, at most 255 bytes.
pub fn normalize_bundle_id(raw: &str) -> Option<String> {
    let id = raw.trim();
    if id.is_empty() || id.len() > 255 {
        return None;
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return None;
    }
    Some(id.to_string())
}

fn normalize_id(kind: NeverKind, raw: &str) -> Option<String> {
    match kind {
        NeverKind::Host => normalize_host(raw),
        NeverKind::App => normalize_bundle_id(raw),
    }
}

#[derive(Debug, Clone, Default)]
pub struct NeverList {
    entries: Vec<NeverEntry>,
}

impl NeverList {
    /// Tolerant: a missing or damaged file is an empty list; entries that no
    /// longer validate are dropped; duplicates collapse; the cap applies.
    pub fn from_json(text: &str) -> NeverList {
        let Ok(file) = serde_json::from_str::<NeverFile>(text) else {
            return NeverList::default();
        };
        let mut list = NeverList::default();
        for e in file.entries {
            if list.entries.len() >= MAX_NEVER {
                break;
            }
            let Some(id) = normalize_id(e.kind, &e.id) else {
                continue;
            };
            if list.contains(e.kind, &id) {
                continue;
            }
            list.entries.push(NeverEntry {
                kind: e.kind,
                id,
                added_ms: e.added_ms,
            });
        }
        list
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(&NeverFile {
            version: 1,
            entries: self.entries.clone(),
        })
        .unwrap_or_else(|_| "{\"version\":1,\"entries\":[]}".to_string())
    }

    pub fn entries(&self) -> &[NeverEntry] {
        &self.entries
    }

    fn contains(&self, kind: NeverKind, id: &str) -> bool {
        self.entries.iter().any(|e| e.kind == kind && e.id == id)
    }

    /// Add (idempotent). `raw` is validated and normalised here.
    pub fn add(&mut self, kind: NeverKind, raw: &str, now_ms: i64) -> Result<(), String> {
        let Some(id) = normalize_id(kind, raw) else {
            return Err(match kind {
                NeverKind::Host => "That is not a plain host name.".to_string(),
                NeverKind::App => "That is not a valid app identifier.".to_string(),
            });
        };
        if self.contains(kind, &id) {
            return Ok(());
        }
        if self.entries.len() >= MAX_NEVER {
            return Err(format!("The list is full ({MAX_NEVER}). Remove one first."));
        }
        self.entries.push(NeverEntry {
            kind,
            id,
            added_ms: now_ms,
        });
        Ok(())
    }

    pub fn remove(&mut self, kind: NeverKind, raw: &str) -> bool {
        let Some(id) = normalize_id(kind, raw) else {
            return false;
        };
        let before = self.entries.len();
        self.entries.retain(|e| !(e.kind == kind && e.id == id));
        self.entries.len() != before
    }

    /// The contract's matching rule: equal, or a subdomain of the entry.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn matches_host(&self, host: &str) -> bool {
        let Some(h) = normalize_host(host) else {
            return false;
        };
        self.entries
            .iter()
            .filter(|e| e.kind == NeverKind::Host)
            .any(|e| h == e.id || h.ends_with(&format!(".{}", e.id)))
    }
}

/// The list plus where it is saved (`None` = memory only, as in tests).
#[derive(Debug, Default)]
pub struct NeverStore {
    list: NeverList,
    path: Option<PathBuf>,
}

impl NeverStore {
    pub fn with_path(path: PathBuf) -> NeverStore {
        let list = std::fs::read_to_string(&path)
            .map(|t| NeverList::from_json(&t))
            .unwrap_or_default();
        NeverStore {
            list,
            path: Some(path),
        }
    }

    pub fn entries(&self) -> Vec<NeverEntry> {
        self.list.entries().to_vec()
    }

    /// Mutate, save, and put the old list back if the save failed.
    fn change(
        &mut self,
        f: impl FnOnce(&mut NeverList) -> Result<bool, String>,
    ) -> Result<(), String> {
        let before = self.list.clone();
        let changed = match f(&mut self.list) {
            Ok(c) => c,
            Err(e) => {
                self.list = before;
                return Err(e);
            }
        };
        if changed {
            if let Err(e) = self.save() {
                self.list = before;
                return Err(format!("Could not save the list: {e}"));
            }
        }
        Ok(())
    }

    fn save(&self) -> std::io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        write_atomic(path, self.list.to_json().as_bytes())
    }

    pub fn add(&mut self, kind: NeverKind, raw: &str, now_ms: i64) -> Result<(), String> {
        self.change(|l| {
            let n = l.entries().len();
            l.add(kind, raw, now_ms)?;
            Ok(l.entries().len() != n)
        })
    }

    pub fn remove(&mut self, kind: NeverKind, raw: &str) -> Result<(), String> {
        self.change(|l| Ok(l.remove(kind, raw)))
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

// ---------------------------------------------------------------------------
// Shared state, hooks, commands
// ---------------------------------------------------------------------------

pub struct CallDetectState {
    tracker: Mutex<Tracker>,
    never: Mutex<NeverStore>,
}

impl CallDetectState {
    pub fn new() -> CallDetectState {
        CallDetectState {
            tracker: Mutex::new(Tracker::new()),
            never: Mutex::new(NeverStore::default()),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

const API_UNKNOWN: u8 = 0;
const API_AVAILABLE: u8 = 1;
const API_UNSUPPORTED: u8 = 2;
static CAPTURE_API: AtomicU8 = AtomicU8::new(API_UNKNOWN);

fn emit_transitions(app: &AppHandle, transitions: &[Transition]) {
    for t in transitions {
        match t {
            Transition::Signal {
                tab,
                mic,
                camera,
                since_ms,
            } => {
                let _ = app.emit(
                    EVENT_SIGNAL,
                    CallSignalPayload {
                        tab_id: *tab,
                        mic: *mic,
                        camera: *camera,
                        since_ms: *since_ms,
                    },
                );
            }
            Transition::Cleared { tab, reason } => {
                let _ = app.emit(
                    EVENT_CLEARED,
                    CallSignalClearedPayload {
                        tab_id: *tab,
                        reason: *reason,
                    },
                );
            }
        }
    }
}

/// Hook for browser.rs: a tab was closed. `Reason::Closed` only from the owner's
/// `close_browser(owner: true)`; `Reason::Gone` from programmatic closes, reaps and
/// pane teardown. A no-op for
/// anything that is not a `browser-<n>` tab or had no open session.
pub fn tab_closed(app: &AppHandle, webview_id: &str, reason: Reason) {
    let Some(tab) = tab_id_from_label(webview_id) else {
        return;
    };
    let Some(state) = app.try_state::<CallDetectState>() else {
        return;
    };
    close_locked(&state.tracker, tab, reason, |ts| emit_transitions(app, ts));
}

/// Remove a tab and emit the clearing transition WHILE HOLDING the tracker
/// lock. The poller emits under the same lock (`tick_locked`), so a
/// `call_signal` for a tab can never reach the UI after that tab's
/// `call_signal_cleared`: whichever side takes the lock first emits first.
fn close_locked(
    tracker: &Mutex<Tracker>,
    tab: u32,
    reason: Reason,
    mut emit: impl FnMut(&[Transition]),
) {
    let mut tr = lock(tracker);
    if let Some(t) = tr.tab_removed(tab, reason, true) {
        emit(&[t]);
    }
}

/// One poll: apply the reads and emit, all under the tracker lock (see `close_locked`).
fn tick_locked(
    tracker: &Mutex<Tracker>,
    now_ms: i64,
    reads: &[(u32, Option<Pair>)],
    live: &[u32],
    mut emit: impl FnMut(&[Transition]),
) {
    let mut tr = lock(tracker);
    let transitions = tr.apply(now_ms, reads, live);
    if !transitions.is_empty() {
        emit(&transitions);
    }
}

/// Start the poller. Call once from `setup`. Loads the never list.
pub fn start(app: AppHandle) {
    if let Some(state) = app.try_state::<CallDetectState>() {
        if let Ok(dir) = app.path().app_data_dir() {
            *lock(&state.never) = NeverStore::with_path(dir.join(NEVER_FILE));
        }
    }
    let _ = std::thread::Builder::new()
        .name("call-detect".into())
        .spawn(move || run(app));
}

fn live_tab_ids(app: &AppHandle) -> Vec<u32> {
    let mut ids: Vec<u32> = app
        .webviews()
        .keys()
        .filter_map(|l| tab_id_from_label(l))
        .collect();
    ids.sort_unstable();
    ids
}

fn run(app: AppHandle) {
    let reader = WebviewReader { app: app.clone() };
    loop {
        std::thread::sleep(POLL_INTERVAL);
        let Some(state) = app.try_state::<CallDetectState>() else {
            return;
        };
        let live = live_tab_ids(&app);
        // No in-app browser tabs and nothing tracked: no ObjC call at all.
        if live.is_empty() && lock(&state.tracker).is_empty() {
            continue;
        }
        let started = Instant::now();
        let reads = read_all(&reader, &live, || started.elapsed() > TICK_READ_BUDGET);
        tick_locked(&state.tracker, now_ms(), &reads, &live, |ts| {
            emit_transitions(&app, ts)
        });
    }
}

/// The real reader: one `with_webview` hop per tab (the `ipc_origin`
/// `current_url_nil_safe` shape).
struct WebviewReader {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    app: AppHandle,
}

impl CaptureReader for WebviewReader {
    fn read(&self, tab: u32) -> Option<Pair> {
        #[cfg(target_os = "macos")]
        {
            let webview = self.app.get_webview(&label_for_tab(tab))?;
            let (tx, rx) = std::sync::mpsc::channel::<Option<Pair>>();
            webview
                .with_webview(move |w| {
                    // Runs on the main thread. Catch both ObjC exceptions and
                    // Rust panics so the release below always happens.
                    let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        objc2::exception::catch(std::panic::AssertUnwindSafe(|| unsafe {
                            read_capture_states(w.inner() as *mut objc2::runtime::AnyObject)
                        }))
                    }));
                    let value = match read {
                        Ok(Ok(v)) => v,
                        _ => None,
                    };
                    let _ = tx.send(value);
                    // SAFETY: `w` is owned by this closure and not used after this.
                    unsafe { crate::ipc_origin::release_platform_webview(&w) };
                })
                .ok()?;
            rx.recv_timeout(READ_TIMEOUT).ok().flatten()
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = tab;
            None
        }
    }
}

/// `-[WKWebView microphoneCaptureState]` and `cameraCaptureState` (macOS 12+,
/// `WKMediaCaptureState` is an `NSInteger`). `respondsToSelector:` first, so an
/// older system answers `None` and records `unsupported` instead of raising.
///
/// # Safety
/// `wk` must be null or a live `WKWebView`, used on the main thread.
#[cfg(target_os = "macos")]
unsafe fn read_capture_states(wk: *mut objc2::runtime::AnyObject) -> Option<Pair> {
    use objc2::msg_send;
    use objc2::runtime::Bool;
    use objc2::sel;
    if wk.is_null() {
        return None;
    }
    let has_mic: Bool = msg_send![wk, respondsToSelector: sel!(microphoneCaptureState)];
    let has_cam: Bool = msg_send![wk, respondsToSelector: sel!(cameraCaptureState)];
    if !has_mic.as_bool() || !has_cam.as_bool() {
        CAPTURE_API.store(API_UNSUPPORTED, Ordering::Relaxed);
        return None;
    }
    let mic: isize = msg_send![wk, microphoneCaptureState];
    let cam: isize = msg_send![wk, cameraCaptureState];
    CAPTURE_API.store(API_AVAILABLE, Ordering::Relaxed);
    Some((Capture::from_raw(mic), Capture::from_raw(cam)))
}

fn capture_api_name() -> &'static str {
    match CAPTURE_API.load(Ordering::Relaxed) {
        API_AVAILABLE => "available",
        API_UNSUPPORTED => "unsupported",
        _ => "unknown",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Once,
    Never,
}

/// The testable core of `call_detect_decline`.
pub fn decline(
    state: &CallDetectState,
    scope: Scope,
    tab_id: Option<u32>,
    host: Option<&str>,
    bundle_id: Option<&str>,
    now_ms: i64,
) -> Result<Vec<NeverEntry>, String> {
    match scope {
        Scope::Once => {
            if host.is_some() || bundle_id.is_some() {
                return Err("Declining once takes a tab, not a host or an app.".to_string());
            }
            let tab = tab_id.ok_or_else(|| "Declining once needs a tab.".to_string())?;
            lock(&state.tracker).decline_once(tab);
            Ok(lock(&state.never).entries())
        }
        Scope::Never => {
            if tab_id.is_some() {
                return Err("Never takes a host or an app, not a tab.".to_string());
            }
            let mut store = lock(&state.never);
            match (host, bundle_id) {
                (Some(h), None) => store.add(NeverKind::Host, h, now_ms)?,
                (None, Some(b)) => store.add(NeverKind::App, b, now_ms)?,
                _ => return Err("Never takes exactly one of a host or an app.".to_string()),
            }
            Ok(store.entries())
        }
    }
}

#[tauri::command]
pub fn call_detect_state(state: tauri::State<'_, CallDetectState>) -> StateSnapshot {
    StateSnapshot {
        capture_api: capture_api_name(),
        tabs: lock(&state.tracker).snapshot(),
    }
}

#[tauri::command]
pub fn call_detect_decline(
    state: tauri::State<'_, CallDetectState>,
    scope: Scope,
    tab_id: Option<u32>,
    host: Option<String>,
    bundle_id: Option<String>,
) -> Result<Vec<NeverEntry>, String> {
    decline(
        &state,
        scope,
        tab_id,
        host.as_deref(),
        bundle_id.as_deref(),
        now_ms(),
    )
}

#[tauri::command]
pub fn call_detect_never_list(state: tauri::State<'_, CallDetectState>) -> Vec<NeverEntry> {
    lock(&state.never).entries()
}

#[tauri::command]
pub fn call_detect_never_remove(
    state: tauri::State<'_, CallDetectState>,
    kind: NeverKind,
    id: String,
) -> Result<Vec<NeverEntry>, String> {
    let mut store = lock(&state.never);
    store.remove(kind, &id)?;
    Ok(store.entries())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const A: Capture = Capture::Active;
    const M: Capture = Capture::Muted;
    const O: Capture = Capture::Off;

    struct Fake(RefCell<BTreeMap<u32, Option<Pair>>>);

    impl Fake {
        fn new() -> Fake {
            Fake(RefCell::new(BTreeMap::new()))
        }
        fn set(&self, tab: u32, v: Option<Pair>) {
            self.0.borrow_mut().insert(tab, v);
        }
    }

    impl CaptureReader for Fake {
        fn read(&self, tab: u32) -> Option<Pair> {
            self.0.borrow().get(&tab).copied().flatten()
        }
    }

    fn step(tr: &mut Tracker, fake: &Fake, now: i64, live: &[u32]) -> Vec<Transition> {
        let reads = read_all(fake, live, || false);
        tr.apply(now, &reads, live)
    }

    fn signal(tab: u32, mic: Capture, camera: Capture, since_ms: i64) -> Transition {
        Transition::Signal {
            tab,
            mic,
            camera,
            since_ms,
        }
    }

    #[test]
    fn labels_map_to_tab_ids_and_only_child_tabs_count() {
        assert_eq!(tab_id_from_label("browser-0"), Some(0));
        assert_eq!(tab_id_from_label("browser-12"), Some(12));
        assert_eq!(tab_id_from_label("browser-popup-3"), None);
        assert_eq!(tab_id_from_label("browser-3f2a-11ee-8c90"), None);
        assert_eq!(tab_id_from_label("browser-99999999999999"), None);
        assert_eq!(tab_id_from_label("main"), None);
        assert_eq!(label_for_tab(7), "browser-7");
    }

    #[test]
    fn capture_values_map_from_wkmediacapturestate() {
        assert_eq!(Capture::from_raw(0), O);
        assert_eq!(Capture::from_raw(1), A);
        assert_eq!(Capture::from_raw(2), M);
        assert_eq!(Capture::from_raw(99), O);
    }

    #[test]
    fn a_state_must_hold_two_polls_and_since_is_the_first_of_them() {
        let (mut tr, fake) = (Tracker::new(), Fake::new());
        fake.set(1, Some((A, O)));
        assert!(step(&mut tr, &fake, 1000, &[1]).is_empty());
        assert_eq!(
            step(&mut tr, &fake, 2000, &[1]),
            vec![signal(1, A, O, 1000)]
        );
        // No change, no event.
        assert!(step(&mut tr, &fake, 3000, &[1]).is_empty());
    }

    #[test]
    fn a_one_poll_blip_emits_nothing_either_way() {
        let (mut tr, fake) = (Tracker::new(), Fake::new());
        fake.set(1, Some((A, O)));
        assert!(step(&mut tr, &fake, 1000, &[1]).is_empty());
        fake.set(1, Some((O, O)));
        assert!(step(&mut tr, &fake, 2000, &[1]).is_empty());
        fake.set(1, Some((A, O)));
        assert!(step(&mut tr, &fake, 3000, &[1]).is_empty());
        assert!(step(&mut tr, &fake, 4000, &[1]).len() == 1);
        // And a one-poll dip during a session is not a change.
        fake.set(1, Some((O, O)));
        assert!(step(&mut tr, &fake, 5000, &[1]).is_empty());
        fake.set(1, Some((A, O)));
        assert!(step(&mut tr, &fake, 6000, &[1]).is_empty());
        assert!(step(&mut tr, &fake, 20000, &[1]).is_empty());
    }

    #[test]
    fn changes_inside_a_session_keep_the_same_since() {
        let (mut tr, fake) = (Tracker::new(), Fake::new());
        fake.set(2, Some((A, O)));
        step(&mut tr, &fake, 1000, &[2]);
        step(&mut tr, &fake, 2000, &[2]);
        fake.set(2, Some((M, A)));
        assert!(step(&mut tr, &fake, 3000, &[2]).is_empty());
        assert_eq!(
            step(&mut tr, &fake, 4000, &[2]),
            vec![signal(2, M, A, 1000)]
        );
        // Muted still counts as in the call: no clear.
        assert!(step(&mut tr, &fake, 30000, &[2]).is_empty());
    }

    #[test]
    fn the_grace_is_eight_seconds_from_the_first_idle_poll() {
        let (mut tr, fake) = (Tracker::new(), Fake::new());
        fake.set(1, Some((A, O)));
        step(&mut tr, &fake, 1000, &[1]);
        step(&mut tr, &fake, 2000, &[1]);
        fake.set(1, Some((O, O)));
        for t in [3000, 4000, 5000, 6000, 7000, 8000, 9000, 10000] {
            assert!(step(&mut tr, &fake, t, &[1]).is_empty(), "t={t}");
        }
        assert_eq!(
            step(&mut tr, &fake, 11000, &[1]),
            vec![Transition::Cleared {
                tab: 1,
                reason: Reason::Ended
            }]
        );
        // Once only, and the snapshot is empty.
        assert!(step(&mut tr, &fake, 12000, &[1]).is_empty());
        assert!(tr.snapshot().is_empty());
        // A later call in the same tab is a new session.
        fake.set(1, Some((A, A)));
        step(&mut tr, &fake, 20000, &[1]);
        assert_eq!(
            step(&mut tr, &fake, 21000, &[1]),
            vec![signal(1, A, A, 20000)]
        );
    }

    #[test]
    fn coming_back_inside_the_grace_continues_the_same_session() {
        let (mut tr, fake) = (Tracker::new(), Fake::new());
        fake.set(1, Some((A, O)));
        step(&mut tr, &fake, 1000, &[1]);
        step(&mut tr, &fake, 2000, &[1]);
        fake.set(1, Some((O, O)));
        step(&mut tr, &fake, 3000, &[1]);
        step(&mut tr, &fake, 4000, &[1]);
        // The snapshot shows the open session with both off.
        let snap = tr.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!((snap[0].mic, snap[0].camera), (O, O));
        fake.set(1, Some((A, O)));
        step(&mut tr, &fake, 5000, &[1]);
        assert_eq!(
            step(&mut tr, &fake, 6000, &[1]),
            vec![signal(1, A, O, 1000)]
        );
        assert!(step(&mut tr, &fake, 30000, &[1]).is_empty());
    }

    #[test]
    fn an_unreadable_tab_holds_its_state() {
        let (mut tr, fake) = (Tracker::new(), Fake::new());
        fake.set(1, Some((A, O)));
        step(&mut tr, &fake, 1000, &[1]);
        step(&mut tr, &fake, 2000, &[1]);
        fake.set(1, None);
        for t in (3..40).map(|s| s * 1000) {
            assert!(step(&mut tr, &fake, t, &[1]).is_empty());
        }
        assert_eq!(tr.snapshot().len(), 1);
    }

    #[test]
    fn an_owner_close_clears_at_once_with_reason_closed_and_a_late_read_cannot_revive_it() {
        let (mut tr, fake) = (Tracker::new(), Fake::new());
        fake.set(1, Some((A, O)));
        step(&mut tr, &fake, 1000, &[1]);
        step(&mut tr, &fake, 2000, &[1]);
        assert_eq!(
            tr.tab_removed(1, Reason::Closed, true),
            Some(Transition::Cleared {
                tab: 1,
                reason: Reason::Closed
            })
        );
        // A read taken before the close arrives afterwards.
        assert!(step(&mut tr, &fake, 3000, &[1]).is_empty());
        assert!(step(&mut tr, &fake, 4000, &[1]).is_empty());
        assert!(tr.snapshot().is_empty());
        // Closing a tab with no session says nothing.
        assert_eq!(tr.tab_removed(9, Reason::Closed, true), None);
    }

    #[test]
    fn a_tab_that_vanishes_is_gone_not_closed() {
        let (mut tr, fake) = (Tracker::new(), Fake::new());
        fake.set(1, Some((A, O)));
        step(&mut tr, &fake, 1000, &[1]);
        step(&mut tr, &fake, 2000, &[1]);
        // The first miss only marks the tab; the second consecutive miss clears it.
        assert!(step(&mut tr, &fake, 3000, &[]).is_empty());
        assert_eq!(
            step(&mut tr, &fake, 4000, &[]),
            vec![Transition::Cleared {
                tab: 1,
                reason: Reason::Gone
            }]
        );
        assert!(tr.is_empty());
        // Not tombstoned: the id reappearing starts a fresh session.
        step(&mut tr, &fake, 5000, &[1]);
        assert_eq!(
            step(&mut tr, &fake, 6000, &[1]),
            vec![signal(1, A, O, 5000)]
        );
    }

    #[test]
    fn a_tab_that_never_captured_leaves_no_trace() {
        let (mut tr, fake) = (Tracker::new(), Fake::new());
        fake.set(1, Some((O, O)));
        for t in 1..20 {
            assert!(step(&mut tr, &fake, t * 1000, &[1]).is_empty());
        }
        assert!(step(&mut tr, &fake, 21000, &[]).is_empty());
        assert!(step(&mut tr, &fake, 22000, &[]).is_empty());
        assert!(tr.is_empty());
    }

    #[test]
    fn decline_once_marks_the_session_and_a_new_session_starts_clean() {
        let (mut tr, fake) = (Tracker::new(), Fake::new());
        assert!(!tr.decline_once(1));
        fake.set(1, Some((A, O)));
        step(&mut tr, &fake, 1000, &[1]);
        step(&mut tr, &fake, 2000, &[1]);
        assert!(tr.decline_once(1));
        assert!(tr.snapshot()[0].dismissed);
        fake.set(1, Some((O, O)));
        for t in 3..13 {
            step(&mut tr, &fake, t * 1000, &[1]);
        }
        assert!(tr.snapshot().is_empty());
        fake.set(1, Some((A, O)));
        step(&mut tr, &fake, 20000, &[1]);
        step(&mut tr, &fake, 21000, &[1]);
        assert!(!tr.snapshot()[0].dismissed);
    }

    #[test]
    fn the_read_budget_stops_reading_and_the_rest_hold() {
        let fake = Fake::new();
        fake.set(1, Some((A, O)));
        fake.set(2, Some((A, O)));
        let mut calls = 0;
        let reads = read_all(&fake, &[1, 2], || {
            calls += 1;
            calls > 1
        });
        assert_eq!(reads.len(), 1);
        assert_eq!(reads[0].0, 1);
    }

    #[test]
    fn host_and_bundle_normalisation() {
        assert_eq!(
            normalize_host(" Meet.Google.com. ").as_deref(),
            Some("meet.google.com")
        );
        assert_eq!(
            normalize_host("xn--bcher-kva.example").as_deref(),
            Some("xn--bcher-kva.example")
        );
        for bad in [
            "",
            ".",
            "a..b",
            "-a.com",
            "a-.com",
            "https://x.com",
            "x.com/path",
            "x.com:443",
            "a b.com",
            "us@x.com",
            "bücher.example",
        ] {
            assert_eq!(normalize_host(bad), None, "{bad}");
        }
        assert_eq!(normalize_host(&"a".repeat(64)), None);
        assert_eq!(
            normalize_bundle_id("us.zoom.xos").as_deref(),
            Some("us.zoom.xos")
        );
        assert_eq!(
            normalize_bundle_id("Cisco-Systems.Spark").as_deref(),
            Some("Cisco-Systems.Spark")
        );
        assert_eq!(normalize_bundle_id("bad id"), None);
        assert_eq!(normalize_bundle_id("a/b"), None);
        assert_eq!(normalize_bundle_id(""), None);
    }

    #[test]
    fn the_never_list_adds_dedupes_matches_subdomains_and_removes() {
        let mut l = NeverList::default();
        l.add(NeverKind::Host, "Zoom.us", 1).unwrap();
        l.add(NeverKind::Host, "zoom.us.", 2).unwrap();
        l.add(NeverKind::App, "us.zoom.xos", 3).unwrap();
        assert_eq!(l.entries().len(), 2);
        assert!(l.matches_host("zoom.us"));
        assert!(l.matches_host("us02web.zoom.us"));
        assert!(!l.matches_host("evilzoom.us"));
        assert!(!l.matches_host("zoom.us.evil.com"));
        assert!(l.add(NeverKind::Host, "https://x.com", 4).is_err());
        assert!(l.remove(NeverKind::Host, "ZOOM.US"));
        assert!(!l.remove(NeverKind::Host, "zoom.us"));
        assert_eq!(l.entries().len(), 1);
    }

    #[test]
    fn the_never_list_is_capped() {
        let mut l = NeverList::default();
        for i in 0..MAX_NEVER {
            l.add(NeverKind::Host, &format!("h{i}.example"), 0).unwrap();
        }
        assert!(l.add(NeverKind::Host, "one-more.example", 0).is_err());
        assert!(
            l.add(NeverKind::Host, "h0.example", 0).is_ok(),
            "an existing entry is not an add"
        );
    }

    #[test]
    fn a_damaged_or_hostile_file_loads_as_a_clean_list() {
        assert!(NeverList::from_json("not json").entries().is_empty());
        assert!(NeverList::from_json("").entries().is_empty());
        let text = r#"{"version":1,"entries":[
            {"kind":"host","id":"Meet.Google.com","addedMs":5},
            {"kind":"host","id":"meet.google.com","addedMs":6},
            {"kind":"host","id":"https://evil/","addedMs":7},
            {"kind":"app","id":"us.zoom.xos","addedMs":8}]}"#;
        let l = NeverList::from_json(text);
        let ids: Vec<&str> = l.entries().iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["meet.google.com", "us.zoom.xos"]);
    }

    fn temp_file() -> PathBuf {
        std::env::temp_dir()
            .join(format!("call-detect-test-{}", uuid::Uuid::new_v4()))
            .join(NEVER_FILE)
    }

    #[test]
    fn the_never_list_survives_a_restart() {
        let path = temp_file();
        {
            let mut s = NeverStore::with_path(path.clone());
            s.add(NeverKind::Host, "meet.google.com", 10).unwrap();
            s.add(NeverKind::App, "us.zoom.xos", 11).unwrap();
        }
        let mut s = NeverStore::with_path(path.clone());
        assert_eq!(s.entries().len(), 2);
        s.remove(NeverKind::Host, "meet.google.com").unwrap();
        let s2 = NeverStore::with_path(path.clone());
        assert_eq!(s2.entries().len(), 1);
        assert_eq!(s2.entries()[0].id, "us.zoom.xos");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_failed_save_leaves_the_list_as_it_was() {
        // The parent "directory" is a file, so create_dir_all fails.
        let base = std::env::temp_dir().join(format!("call-detect-test-{}", uuid::Uuid::new_v4()));
        std::fs::write(&base, b"x").unwrap();
        let mut s = NeverStore {
            list: NeverList::default(),
            path: Some(base.join(NEVER_FILE)),
        };
        assert!(s.add(NeverKind::Host, "meet.google.com", 1).is_err());
        assert!(s.entries().is_empty());
        let _ = std::fs::remove_file(&base);
    }

    #[test]
    fn decline_validates_its_shape() {
        let state = CallDetectState::new();
        assert!(decline(&state, Scope::Once, None, None, None, 1).is_err());
        assert!(decline(&state, Scope::Once, Some(1), Some("x.com"), None, 1).is_err());
        assert!(decline(&state, Scope::Never, Some(1), Some("x.com"), None, 1).is_err());
        assert!(decline(&state, Scope::Never, None, None, None, 1).is_err());
        assert!(decline(&state, Scope::Never, None, Some("x.com"), Some("a.b"), 1).is_err());
        assert!(decline(&state, Scope::Never, None, Some("not a host"), None, 1).is_err());
        let list = decline(&state, Scope::Never, None, Some("Meet.Google.com"), None, 1).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].kind, NeverKind::Host);
        assert_eq!(list[0].id, "meet.google.com");
        let list = decline(&state, Scope::Never, None, None, Some("us.zoom.xos"), 2).unwrap();
        assert_eq!(list.len(), 2);
        // Once leaves the list alone and reports it.
        assert_eq!(
            decline(&state, Scope::Once, Some(5), None, None, 3)
                .unwrap()
                .len(),
            2
        );
    }

    fn open_session(tr: &mut Tracker, fake: &Fake, tab: u32) {
        fake.set(tab, Some((A, O)));
        step(tr, fake, 1000, &[tab]);
        assert_eq!(step(tr, fake, 2000, &[tab]), vec![signal(tab, A, O, 1000)]);
    }

    #[test]
    fn an_owner_close_between_two_polls_surfaces_as_closed_never_gone() {
        // Poller tick sees the webview missing (live computed after close()), then the hook runs.
        let (mut tr, fake) = (Tracker::new(), Fake::new());
        open_session(&mut tr, &fake, 1);
        assert!(
            step(&mut tr, &fake, 3000, &[]).is_empty(),
            "one miss is not gone"
        );
        assert_eq!(
            tr.tab_removed(1, Reason::Closed, true),
            Some(Transition::Cleared {
                tab: 1,
                reason: Reason::Closed
            })
        );
        // The next tick has nothing left to report.
        assert!(step(&mut tr, &fake, 4000, &[]).is_empty());
        assert!(step(&mut tr, &fake, 5000, &[]).is_empty());
    }

    #[test]
    fn a_close_hook_then_a_poller_tick_emits_closed_once() {
        let (mut tr, fake) = (Tracker::new(), Fake::new());
        open_session(&mut tr, &fake, 1);
        assert_eq!(
            tr.tab_removed(1, Reason::Closed, true),
            Some(Transition::Cleared {
                tab: 1,
                reason: Reason::Closed
            })
        );
        for t in [3000, 4000, 5000] {
            assert!(step(&mut tr, &fake, t, &[]).is_empty());
            assert!(
                step(&mut tr, &fake, t + 500, &[1]).is_empty(),
                "a tombstoned tab cannot return"
            );
        }
    }

    #[test]
    fn a_missing_tab_that_comes_back_is_not_gone() {
        let (mut tr, fake) = (Tracker::new(), Fake::new());
        open_session(&mut tr, &fake, 1);
        assert!(step(&mut tr, &fake, 3000, &[]).is_empty());
        assert!(step(&mut tr, &fake, 4000, &[1]).is_empty());
        // The miss counter restarted: one more miss is again only a mark.
        assert!(step(&mut tr, &fake, 5000, &[]).is_empty());
        assert_eq!(tr.snapshot().len(), 1);
        assert_eq!(
            step(&mut tr, &fake, 6000, &[]),
            vec![Transition::Cleared {
                tab: 1,
                reason: Reason::Gone
            }]
        );
    }

    #[test]
    fn hooks_and_ticks_emit_under_the_lock_so_signal_never_follows_cleared() {
        use std::sync::Arc;
        // The tick that starts the session and the close race on many tabs; the
        // emit log is appended inside the lock, so its order is the delivery order.
        for round in 0..200u32 {
            let tracker = Arc::new(Mutex::new(Tracker::new()));
            let log: Arc<Mutex<Vec<Transition>>> = Arc::new(Mutex::new(Vec::new()));
            let tab = round + 1;
            // First poll of the session happens before the race.
            let reads = vec![(tab, Some((A, O)))];
            tick_locked(&tracker, 1000, &reads, &[tab], |_| {});
            let t1 = {
                let (tracker, log) = (tracker.clone(), log.clone());
                std::thread::spawn(move || {
                    let reads = vec![(tab, Some((A, O)))];
                    tick_locked(&tracker, 2000, &reads, &[tab], |ts| {
                        assert!(
                            tracker.try_lock().is_err(),
                            "tick emitted without holding the lock"
                        );
                        log.lock().unwrap().extend_from_slice(ts)
                    });
                })
            };
            let t2 = {
                let (tracker, log) = (tracker.clone(), log.clone());
                std::thread::spawn(move || {
                    close_locked(&tracker, tab, Reason::Closed, |ts| {
                        assert!(
                            tracker.try_lock().is_err(),
                            "close emitted without holding the lock"
                        );
                        log.lock().unwrap().extend_from_slice(ts)
                    });
                })
            };
            t1.join().unwrap();
            t2.join().unwrap();
            let log = log.lock().unwrap();
            let cleared_at = log
                .iter()
                .position(|t| matches!(t, Transition::Cleared { .. }));
            if let Some(c) = cleared_at {
                assert!(
                    !log[c..]
                        .iter()
                        .any(|t| matches!(t, Transition::Signal { .. })),
                    "signal after cleared: {log:?}"
                );
                assert_eq!(
                    log[c],
                    Transition::Cleared {
                        tab,
                        reason: Reason::Closed
                    }
                );
            }
            // Either way the tab is gone from the tracker.
            assert!(tracker.lock().unwrap().snapshot().is_empty());
        }
    }

    #[test]
    fn tick_then_close_and_close_then_tick_orders_are_pinned() {
        // Tick first: the signal is emitted, then the close clears it.
        let tracker = Mutex::new(Tracker::new());
        let log = RefCell::new(Vec::new());
        tick_locked(&tracker, 1000, &[(1, Some((A, O)))], &[1], |ts| {
            assert!(
                tracker.try_lock().is_err(),
                "emitted without holding the lock"
            );
            log.borrow_mut().extend_from_slice(ts)
        });
        tick_locked(&tracker, 2000, &[(1, Some((A, O)))], &[1], |ts| {
            assert!(
                tracker.try_lock().is_err(),
                "emitted without holding the lock"
            );
            log.borrow_mut().extend_from_slice(ts)
        });
        close_locked(&tracker, 1, Reason::Closed, |ts| {
            assert!(
                tracker.try_lock().is_err(),
                "emitted without holding the lock"
            );
            log.borrow_mut().extend_from_slice(ts)
        });
        assert_eq!(
            *log.borrow(),
            vec![
                signal(1, A, O, 1000),
                Transition::Cleared {
                    tab: 1,
                    reason: Reason::Closed
                }
            ]
        );
        // Close first: a stale read applied afterwards emits nothing.
        let tracker = Mutex::new(Tracker::new());
        let log = RefCell::new(Vec::new());
        tick_locked(&tracker, 1000, &[(2, Some((A, O)))], &[2], |ts| {
            assert!(
                tracker.try_lock().is_err(),
                "emitted without holding the lock"
            );
            log.borrow_mut().extend_from_slice(ts)
        });
        close_locked(&tracker, 2, Reason::Closed, |ts| {
            assert!(
                tracker.try_lock().is_err(),
                "emitted without holding the lock"
            );
            log.borrow_mut().extend_from_slice(ts)
        });
        tick_locked(&tracker, 2000, &[(2, Some((A, O)))], &[2], |ts| {
            assert!(
                tracker.try_lock().is_err(),
                "emitted without holding the lock"
            );
            log.borrow_mut().extend_from_slice(ts)
        });
        tick_locked(&tracker, 3000, &[(2, Some((A, O)))], &[2], |ts| {
            assert!(
                tracker.try_lock().is_err(),
                "emitted without holding the lock"
            );
            log.borrow_mut().extend_from_slice(ts)
        });
        assert!(log.borrow().is_empty());
    }

    #[test]
    fn payloads_serialise_as_the_contract_says() {
        let s = serde_json::to_value(CallSignalPayload {
            tab_id: 3,
            mic: A,
            camera: O,
            since_ms: 9,
        })
        .unwrap();
        assert_eq!(
            s,
            serde_json::json!({"tabId": 3, "mic": "active", "camera": "off", "sinceMs": 9})
        );
        let c = serde_json::to_value(CallSignalClearedPayload {
            tab_id: 3,
            reason: Reason::Closed,
        })
        .unwrap();
        assert_eq!(c, serde_json::json!({"tabId": 3, "reason": "closed"}));
        let n = serde_json::to_value(NeverEntry {
            kind: NeverKind::App,
            id: "x.y".into(),
            added_ms: 4,
        })
        .unwrap();
        assert_eq!(
            n,
            serde_json::json!({"kind": "app", "id": "x.y", "addedMs": 4})
        );
        assert_eq!(serde_json::to_value(M).unwrap(), serde_json::json!("muted"));
    }

    /// Source text before the test module, with comment lines dropped.
    fn code_only() -> String {
        let src = include_str!("call_detect.rs");
        let head = src
            .split(concat!("#[cfg(test)]", "\nmod tests"))
            .next()
            .unwrap();
        head.lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn the_signal_payload_has_exactly_the_contract_fields() {
        let code = code_only();
        let body = code
            .split(concat!("pub struct CallSignal", "Payload {"))
            .nth(1)
            .and_then(|t| t.split('}').next())
            .expect("payload struct");
        let fields: Vec<&str> = body
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with("pub "))
            .map(|l| {
                l.trim_start_matches("pub ")
                    .split(':')
                    .next()
                    .unwrap()
                    .trim()
            })
            .collect();
        assert_eq!(fields, vec!["tab_id", "mic", "camera", "since_ms"]);
        let body = code
            .split(concat!("pub struct CallSignalCleared", "Payload {"))
            .nth(1)
            .and_then(|t| t.split('}').next())
            .expect("cleared struct");
        let fields: Vec<&str> = body
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with("pub "))
            .map(|l| {
                l.trim_start_matches("pub ")
                    .split(':')
                    .next()
                    .unwrap()
                    .trim()
            })
            .collect();
        assert_eq!(fields, vec!["tab_id", "reason"]);
    }

    #[test]
    fn events_are_plain_app_emits_and_nothing_here_touches_the_recorder() {
        let code = code_only();
        for banned in [
            concat!("emit", "_to("),
            concat!("emit", "_filter"),
            concat!("emit", "_str_to"),
            concat!("meeting_", "recorder"),
            concat!("meeting_", "start"),
            concat!("Meeting", "RecorderState"),
        ] {
            assert!(!code.contains(banned), "call_detect must not use {banned}");
        }
        assert!(code.contains("app.emit("));
    }

    #[test]
    fn no_capability_grants_the_remote_origin_the_event_listen_permission() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("capabilities");
        let mut seen = 0;
        for entry in std::fs::read_dir(&dir).expect("capabilities dir") {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let v: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert!(
                v.get("remote").is_none(),
                "{} gained a remote block",
                path.display()
            );
            seen += 1;
        }
        assert!(seen >= 1);
    }

    #[test]
    fn no_inline_or_runtime_capability_grants_the_remote_origin_anything() {
        // Inline capabilities in any tauri*.conf.json: only string references to files are allowed.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut confs = 0;
        for entry in std::fs::read_dir(root).expect("src-tauri dir") {
            let path = entry.unwrap().path();
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            if !(name.starts_with("tauri") && name.ends_with(".conf.json")) {
                continue;
            }
            confs += 1;
            let v: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            if let Some(caps) = v
                .pointer("/app/security/capabilities")
                .and_then(|c| c.as_array())
            {
                for c in caps {
                    assert!(c.is_string(), "{name} declares an inline capability: {c}");
                }
            }
            assert!(
                v.pointer("/app/security/capabilities")
                    .is_none_or(|c| c.is_array()),
                "{name}"
            );
        }
        assert!(confs >= 1);
        // Every file in capabilities/ (any extension) has no remote block.
        for entry in std::fs::read_dir(root.join("capabilities")).expect("capabilities dir") {
            let path = entry.unwrap().path();
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(
                !text.contains("\"remote\""),
                "{} mentions a remote block",
                path.display()
            );
            assert!(
                !text.contains("\nremote"),
                "{} mentions a remote block",
                path.display()
            );
        }
        // Nothing in the Rust sources adds a capability at runtime.
        for entry in std::fs::read_dir(root.join("src")).expect("src dir") {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let code: String = text
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .filter(|l| !l.contains("concat!("))
                .collect::<Vec<_>>()
                .join("\n");
            for banned in [
                concat!("add_", "capability"),
                concat!("Capability", "Builder"),
                concat!("Capability", "::new"),
            ] {
                assert!(!code.contains(banned), "{} uses {banned}", path.display());
            }
        }
    }

    #[test]
    fn the_poller_and_the_close_hook_go_through_the_locked_helpers_and_nothing_emits_outside_them()
    {
        let code = code_only();
        let run = code
            .split("fn run(app: AppHandle)")
            .nth(1)
            .and_then(|t| t.split("\n}\n").next())
            .expect("run body");
        assert!(
            run.contains("tick_locked("),
            "the poller must emit through tick_locked"
        );
        assert!(
            !run.contains("emit_transitions(&app, &transitions)") && !run.contains(".apply("),
            "no apply/emit outside the lock"
        );
        let hook = code
            .split("pub fn tab_closed(")
            .nth(1)
            .and_then(|t| t.split("\n}\n").next())
            .expect("tab_closed body");
        assert!(
            hook.contains("close_locked("),
            "tab_closed must emit through close_locked"
        );
        assert!(
            !hook.contains(".tab_removed("),
            "tab_closed must not touch the tracker directly"
        );
        // emit_transitions is called only from those two closures.
        assert_eq!(
            code.matches("emit_transitions(").count(),
            3,
            "definition plus the two locked callers"
        );
    }

    #[test]
    fn no_rust_code_listens_for_the_call_events() {
        // Emitting under the tracker lock is safe only while nothing in Rust
        // listens to these events (a listener could re-enter the tracker from
        // inside `emit`). A Rust listener needs its own design review.
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let head = text
                .split(concat!("#[cfg(test)]", "\nmod tests"))
                .next()
                .unwrap();
            let code: String = head
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n");
            let is_self = path.file_name().and_then(|n| n.to_str()) == Some("call_detect.rs");
            for banned in [
                concat!(".lis", "ten("),
                concat!("lis", "ten_any("),
                concat!(".on", "ce("),
                concat!("on", "ce_any("),
            ] {
                assert!(
                    !code.contains(banned),
                    "{} uses {banned}: Rust listeners are not allowed",
                    path.display()
                );
            }
            if !is_self {
                for name in [
                    concat!("EVENT_", "SIGNAL"),
                    concat!("EVENT_", "CLEARED"),
                    concat!("\"call_", "signal"),
                ] {
                    assert!(!code.contains(name), "{} refers to {name}", path.display());
                }
            }
        }
    }
}
