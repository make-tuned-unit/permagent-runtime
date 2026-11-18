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
//! - `closed`: the OWNER closed the tab (the `close_browser` command). Emitted immediately, no grace. This is the only reason that may start the 8 s end countdown ("The call tab was closed...").
//! - `gone`: the tab vanished any other way (`reap_orphan_browsers` after a shell reload, a pane window teardown, or the poller finding the webview missing). Emitted immediately. It must NEVER start the countdown. Treat it as "off the microphone since the event", and show `call-over` after the UI's own 8 s grace.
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
//! The calendar event whose start is within 2 minutes before to 10 minutes after now (the closest start wins, a declined or all-day event is skipped). Never prompts for calendar access: when access is not already full it returns `null`, as it does when nothing matches or EventKit fails. The UI calls it at most once a minute and when an offer is built. Notes are never returned; only the extracted link.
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
