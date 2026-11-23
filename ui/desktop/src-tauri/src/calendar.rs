//! Apple Calendar access through EventKit, asked for by the signed app.
//!
//! The user's report: "i cant find anywhere to grant access to my iCal so my
//! calendar can sync". There was nowhere. The daemon reads Calendar by sending
//! Apple events to Calendar.app (`osascript`, in goose-server's
//! `dashboard_cards.rs`), and macOS answers that with -1743 and no prompt —
//! partly because TCC attributes the request to whatever started `permagentd`,
//! which on the normal installed setup is launchd, a bare executable with no
//! Info.plist and nothing to put a prompt on.
//!
//! So the request comes from here instead. `Permagent.app` is a signed bundle
//! with `NSCalendarsFullAccessUsageDescription` in its Info.plist, so when this
//! process asks EventKit for access macOS shows the real system prompt, lists
//! Permagent under System Settings > Privacy & Security > Calendars, and lets
//! the user change their mind there later. The Home Calendar card calls these
//! commands directly; the daemon's AppleScript path is left alone.
//!
//! Follows the ObjC conventions in `accessibility.rs`: every call into
//! Objective-C is wrapped in `objc2::exception::catch`, and every failure
//! degrades to an answer the UI can render rather than to a crash. A calendar
//! we cannot read must never be an app that will not start.

use serde::Serialize;

/// One event as the Calendar card draws it. Times are Unix epoch
/// milliseconds so the webview formats them in the user's own locale.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CalendarEvent {
    /// EventKit's `eventIdentifier`; empty when EventKit supplied none. A
    /// recurring event shares it across occurrences, so the webview keys on
    /// id + start.
    pub id: String,
    pub title: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub all_day: bool,
    /// The title of the calendar the event lives in ("Work", "Home", ...).
    pub calendar: String,
    pub location: Option<String>,
    /// How many people are invited (0 for a personal event).
    pub attendees: u32,
    /// The event's URL field (a meeting link), when it has one.
    pub url: Option<String>,
    /// Invitees other than the owner, at most `MAX_PEOPLE`, with an email when
    /// EventKit gives one. `attendees` above stays the raw count.
    pub people: Vec<Person>,
    /// The first call link found in the url, location or notes (https, known
    /// call host). The notes themselves are never returned.
    pub call_link: Option<String>,
    pub call_host: Option<String>,
    /// The owner has declined this event.
    pub declined: bool,
}

/// System Settings > Privacy & Security > Calendars. When access has been
/// denied, macOS will never prompt again, so this pane is the only way back —
/// the card links straight to it rather than describing where it is.
#[cfg(target_os = "macos")]
const PRIVACY_CALENDARS_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Calendars";

/// Current EventKit authorization for events, as the name the webview
/// switches on: `notDetermined`, `restricted`, `denied`, `fullAccess`,
/// `writeOnly`, or `unsupported` off macOS / on any failure to ask.
#[tauri::command]
pub fn calendar_authorization_status() -> String {
    #[cfg(target_os = "macos")]
    {
        macos::status_name(macos::status()).to_string()
    }
    #[cfg(not(target_os = "macos"))]
    {
        "unsupported".to_string()
    }
}

/// Ask for full access to events. Shows the system prompt the first time, and
/// the "upgrade to full access" prompt once for an app that holds write-only
/// access; after that macOS answers from the stored decision without asking, so this
/// resolves immediately with the current status. Resolves with the status
/// AFTER the request, in the same vocabulary as
/// `calendar_authorization_status` — or with `timedOut` when macOS never
/// answered (see `macos::TIMED_OUT`), which no status read ever returns.
#[tauri::command]
pub async fn request_calendar_access() -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        // The completion handler fires only once the user answers the prompt,
        // which can take minutes. Waiting for it on a blocking-pool thread
        // keeps it off both the AppKit main thread and the async executor.
        tauri::async_runtime::spawn_blocking(macos::request_access_blocking)
            .await
            .map_err(|e| e.to_string())?
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok("unsupported".to_string())
    }
}

/// Events from the start of today through the end of day `days` (1 = today
/// only), across every calendar the user has in Calendar.app, sorted by start.
/// Errors when access has not been granted, so an empty list always means
/// "nothing scheduled" and never "not allowed to look".
#[tauri::command]
pub async fn calendar_upcoming_events(days: Option<u32>) -> Result<Vec<CalendarEvent>, String> {
    #[cfg(target_os = "macos")]
    {
        let days = days.unwrap_or(1).clamp(1, 31);
        tauri::async_runtime::spawn_blocking(move || macos::upcoming_events(days))
            .await
            .map_err(|e| e.to_string())?
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = days;
        Err("Calendar access needs macOS".to_string())
    }
}

/// Events overlapping `[start, end)`, both RFC 3339 timestamps, across every
/// calendar, sorted by start. The Day / Week / Month views ask for their own
/// visible range with this; `calendar_upcoming_events` stays for callers that
/// only want "today". The window is capped at 62 days so a bad argument cannot
/// ask EventKit for years of events. Errors when access has not been granted.
#[tauri::command]
pub async fn calendar_events_in_range(
    start: String,
    end: String,
) -> Result<Vec<CalendarEvent>, String> {
    #[cfg(target_os = "macos")]
    {
        let (start_secs, end_secs) = parse_range(&start, &end)?;
        tauri::async_runtime::spawn_blocking(move || macos::events_between(start_secs, end_secs))
            .await
            .map_err(|e| e.to_string())?
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (start, end);
        Err("Calendar access needs macOS".to_string())
    }
}

/// Bring Calendar.app forward. A fixed command line: nothing from the webview
/// reaches it, for the same reason as `open_calendar_privacy_settings`.
#[tauri::command]
pub fn open_calendar_app() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("/usr/bin/open")
            .args(["-a", "Calendar"])
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("Calendar.app is macOS-only".to_string())
    }
}

/// Unix-second bounds from two RFC 3339 strings; `end` must be after `start`
/// and at most 62 days later.
#[cfg(any(target_os = "macos", test))]
fn parse_range(start: &str, end: &str) -> Result<(i64, i64), String> {
    let s = chrono::DateTime::parse_from_rfc3339(start)
        .map_err(|e| format!("bad start: {e}"))?
        .timestamp();
    let e = chrono::DateTime::parse_from_rfc3339(end)
        .map_err(|e| format!("bad end: {e}"))?
        .timestamp();
    if e <= s {
        return Err("end must be after start".to_string());
    }
    if e - s > 62 * 86_400 {
        return Err("range is longer than 62 days".to_string());
    }
    Ok((s, e))
}

/// Open the Calendars privacy pane. A fixed URL — nothing from the webview
/// reaches the command line. Done natively because the shell plugin's `open`
/// scope only admits http(s)/mailto/tel, and would refuse this scheme.
#[tauri::command]
pub fn open_calendar_privacy_settings() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("/usr/bin/open")
            .arg(PRIVACY_CALENDARS_URL)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("Calendar settings are macOS-only".to_string())
    }
}

/// Unix-second bounds of `[local midnight today, local midnight today + days)`.
/// Starting at midnight rather than now keeps this morning's meetings on the
/// card for the rest of the day, matching what the daemon's card showed.
#[cfg(any(target_os = "macos", test))]
fn day_window(days: u32) -> (i64, i64) {
    use chrono::{Days, Local, NaiveDate, TimeZone};

    fn local_midnight(date: NaiveDate) -> Option<i64> {
        let naive = date.and_hms_opt(0, 0, 0)?;
        // `earliest` covers the DST-gap day where midnight is ambiguous.
        Local
            .from_local_datetime(&naive)
            .earliest()
            .map(|d| d.timestamp())
    }

    let today = Local::now().date_naive();
    let start = local_midnight(today).unwrap_or_else(|| Local::now().timestamp());
    let end = today
        .checked_add_days(Days::new(u64::from(days.max(1))))
        .and_then(local_midnight)
        .unwrap_or(start + i64::from(days.max(1)) * 86_400);
    (start, end)
}

// ---------------------------------------------------------------------------
// Call detection (node D2): people, call links, "the event happening now".
// Contract: call_detect.rs. Pure helpers first; the EventKit reads are in `macos`.
// ---------------------------------------------------------------------------

/// At most this many invitees are returned per event.
pub const MAX_PEOPLE: usize = 50;
/// `calendar_now` takes an event that starts up to this long AFTER now (the
/// quiet line appears 2 minutes before the start)...
pub const NOW_EARLY_MS: i64 = 2 * 60 * 1000;
/// ...or started up to this long BEFORE now (a late joiner still gets the title).
pub const NOW_LATE_MS: i64 = 10 * 60 * 1000;

/// An invitee. `email` comes from the participant's `mailto:` URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Person {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

/// `mailto:Ann@Example.com?subject=x` to `ann@example.com`. Anything that is
/// not a plain single address is `None`.
pub fn email_from_mailto(url: &str) -> Option<String> {
    let (scheme, rest) = url.trim().split_once(':')?;
    if !scheme.eq_ignore_ascii_case("mailto") {
        return None;
    }
    let addr = rest.split('?').next()?.trim();
    if addr.is_empty() || addr.len() > 254 {
        return None;
    }
    if addr
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '%' | '<' | '>' | ',' | ';' | '"'))
    {
        return None;
    }
    let (local, domain) = addr.split_once('@')?;
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return None;
    }
    Some(addr.to_ascii_lowercase())
}

/// One invitee from EventKit's name and URL. A missing name falls back to the
/// address; neither gives `None`.
pub fn person_from(name: Option<&str>, url: Option<&str>) -> Option<Person> {
    let email = url.and_then(email_from_mailto);
    let name = name.map(str::trim).filter(|n| !n.is_empty());
    match (name, email) {
        (Some(n), email) => Some(Person {
            name: n.chars().take(120).collect(),
            email,
        }),
        (None, Some(e)) => Some(Person {
            name: e.clone(),
            email: Some(e),
        }),
        (None, None) => None,
    }
}

fn host_is_or_under(host: &str, base: &str) -> bool {
    host == base
        || (host.len() > base.len()
            && host.ends_with(base)
            && host.as_bytes()[host.len() - base.len() - 1] == b'.')
}

/// Is this an https link to a known call host (Zoom, Meet, Teams, Webex,
/// Whereby, Around, FaceTime, and a few more) with a real path?
pub fn is_call_url(url: &url::Url) -> bool {
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return false;
    }
    if url.path().len() < 2 {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let under = |b: &str| host_is_or_under(host, b);
    let path = url.path();
    // Marketing, help and download pages on a listed host are not calls.
    let first_label = host.split('.').next().unwrap_or("");
    let help_host = matches!(
        first_label,
        "support" | "help" | "developer" | "developers" | "community" | "www"
    );
    let zoom_join = ["/j/", "/my/", "/wc/", "/s/", "/w/"]
        .iter()
        .any(|p| path.starts_with(p));
    (host == "meet.google.com" && !path.starts_with("/landing"))
        || ((under("zoom.us") || under("zoom.com") || under("zoomgov.com")) && zoom_join)
        || (host == "teams.microsoft.com"
            && (path.starts_with("/l/meetup-join/") || path.starts_with("/meet/")))
        || (host == "teams.live.com" && path.starts_with("/meet/"))
        || (under("teams.microsoft.us")
            && (path.starts_with("/l/meetup-join/") || path.starts_with("/meet/")))
        || (under("webex.com") && !help_host)
        || under("whereby.com")
        || under("around.co")
        || host == "facetime.apple.com"
        || host == "meet.jit.si"
        || under("8x8.vc")
        || (under("daily.co") && first_label != "www")
        || under("gather.town")
        || under("riverside.fm")
        || (host == "cal.com" && url.path().starts_with("/video/"))
}

/// Most bytes of one text that are scanned for a link.
pub const MAX_SCAN_BYTES: usize = 64 * 1024;
/// A candidate longer than this is skipped, not parsed.
pub const MAX_CANDIDATE_BYTES: usize = 2048;
/// Most `https://` candidates examined per text.
pub const MAX_CANDIDATES: usize = 32;

/// Characters that end a link candidate.
fn is_delimiter(c: char) -> bool {
    c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | '(' | ')' | '[' | ']')
}

/// Largest index `<= max` that is a char boundary of `s`.
fn floor_boundary(s: &str, max: usize) -> usize {
    let mut i = max.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// The first call link in `texts` (searched in the order given, each text left
/// to right), as `(link, host)`. Texts are the event's url, location and notes;
/// the notes themselves never leave this function.
///
/// Bounded: at most `MAX_SCAN_BYTES` of each text, `MAX_CANDIDATES` candidates
/// per text, `MAX_CANDIDATE_BYTES` per candidate, so the work is linear in the
/// (capped) input however hostile the text.
pub fn extract_call_link(texts: &[Option<&str>]) -> Option<(String, String)> {
    const SCHEME: &str = "https://";
    for text in texts.iter().flatten() {
        let cut = floor_boundary(text, MAX_SCAN_BYTES);
        // What follows the cut in the full text (None when nothing was cut off).
        let after_cut = text[cut..].chars().next();
        let text = &text[..cut];
        // ASCII lower-casing keeps every byte offset.
        let lower = text.to_ascii_lowercase();
        let mut from = 0usize;
        let mut candidates = 0usize;
        while let Some(i) = lower[from..].find(SCHEME) {
            if candidates >= MAX_CANDIDATES {
                break;
            }
            candidates += 1;
            let start = from + i;
            let rest = &text[start..];
            let window = &rest[..floor_boundary(rest, MAX_CANDIDATE_BYTES + 1)];
            let end = window
                .find(is_delimiter)
                // No delimiter: the text ends inside the window (the candidate
                // runs to the end), or the candidate is too long and is skipped.
                // A candidate that runs into the 64 KB cut is kept only when the
                // full text ends it right there; otherwise it is truncated and dropped.
                .or(
                    if rest.len() <= MAX_CANDIDATE_BYTES && after_cut.is_none_or(is_delimiter) {
                        Some(rest.len())
                    } else {
                        None
                    },
                );
            if let Some(end) = end {
                let candidate = window[..end.min(window.len())]
                    .trim_end_matches(['.', ',', ';', ':', '!', '?']);
                if let Ok(parsed) = url::Url::parse(candidate) {
                    if is_call_url(&parsed) {
                        if let Some(host) = parsed.host_str() {
                            return Some((parsed.to_string(), host.to_string()));
                        }
                    }
                }
            }
            from = start + SCHEME.len();
        }
    }
    None
}

/// Folds one attendee row into the people list and the owner-declined flag.
/// `details` (the name and the raw `URL` string, both read from EventKit) runs
/// only for a row that can still be added: never for the owner, never past
/// `MAX_PEOPLE`.
pub fn fold_attendee(
    people: &mut Vec<Person>,
    declined: &mut bool,
    is_current_user: bool,
    status_declined: bool,
    details: impl FnOnce() -> (Option<String>, Option<String>),
) {
    if is_current_user {
        if status_declined {
            *declined = true;
        }
        return;
    }
    if people.len() >= MAX_PEOPLE {
        return;
    }
    let (name, mailto) = details();
    if let Some(person) = person_from(name.as_deref(), mailto.as_deref()) {
        people.push(person);
    }
}

/// The event `calendar_now` reports: starts within `[now - NOW_LATE_MS (10 min),
/// now + NOW_EARLY_MS (2 min)]`, has not ended, is not all-day and not declined by the
/// owner; the closest start wins, an event with a call link first on a tie.
pub fn pick_now_event(events: &[CalendarEvent], now_ms: i64) -> Option<&CalendarEvent> {
    events
        .iter()
        .filter(|e| {
            !e.all_day
                && !e.declined
                && e.end_ms > now_ms
                && e.start_ms >= now_ms - NOW_LATE_MS
                && e.start_ms <= now_ms + NOW_EARLY_MS
        })
        .min_by_key(|e| ((e.start_ms - now_ms).abs(), e.call_link.is_none()))
}

/// What `calendar_now` returns (contract: `CalendarNow`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CalendarNow {
    pub event_id: String,
    pub title: String,
    pub starts_at_ms: i64,
    pub ends_at_ms: i64,
    pub attendees: Vec<Person>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_link: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_host: Option<String>,
}

impl From<&CalendarEvent> for CalendarNow {
    fn from(e: &CalendarEvent) -> CalendarNow {
        CalendarNow {
            event_id: e.id.clone(),
            title: e.title.clone(),
            starts_at_ms: e.start_ms,
            ends_at_ms: e.end_ms,
            attendees: e.people.clone(),
            call_link: e.call_link.clone(),
            call_host: e.call_host.clone(),
        }
    }
}

/// The calendar event happening about now, for pre-filling the Start popover
/// and for the call-detection rules. NEVER asks for calendar access: when
/// access is not already full (not determined, denied, write-only, restricted,
/// or any EventKit failure) the answer is `None`.
#[tauri::command]
pub async fn calendar_now() -> Option<CalendarNow> {
    #[cfg(target_os = "macos")]
    {
        tauri::async_runtime::spawn_blocking(macos::now_event)
            .await
            .ok()
            .flatten()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::CalendarEvent;
    use block2::RcBlock;
    use objc2::runtime::Bool;
    use objc2_event_kit::{EKAuthorizationStatus, EKEntityType, EKEventStore, EKParticipantStatus};
    use objc2_foundation::{NSDate, NSError};
    use std::panic::AssertUnwindSafe;
    use std::sync::mpsc;
    use std::time::Duration;

    /// How long to wait for the user to answer the system prompt before
    /// giving up and reporting `TIMED_OUT`.
    const PROMPT_WAIT: Duration = Duration::from_secs(300);

    /// What the request reports when the completion handler never fired: the
    /// prompt went unanswered for `PROMPT_WAIT` (the screen locked, the user
    /// walked away), or EventKit dropped the handler without calling it.
    /// This used to report the unchanged status instead, and from write-only
    /// that is indistinguishable from macOS answering "write-only again" — so
    /// the card retired Allow Full Access for System Settings although nobody
    /// had seen the prompt — the case a locked screen during QA exposed.
    /// `calendarAccess.ts` (`REQUEST_TIMED_OUT`) spells the same string.
    pub const TIMED_OUT: &str = "timedOut";

    /// A sentinel for "could not ask" — not an EventKit value.
    const UNKNOWN: EKAuthorizationStatus = EKAuthorizationStatus(-1);

    pub fn status() -> EKAuthorizationStatus {
        objc2::exception::catch(AssertUnwindSafe(|| unsafe {
            EKEventStore::authorizationStatusForEntityType(EKEntityType::Event)
        }))
        .unwrap_or(UNKNOWN)
    }

    /// Compared by value rather than matched: on macOS 13 and earlier the
    /// value 3 is spelled `Authorized`, on 14+ `FullAccess` — same number,
    /// same meaning for reading events.
    pub fn status_name(s: EKAuthorizationStatus) -> &'static str {
        if s == EKAuthorizationStatus::NotDetermined {
            "notDetermined"
        } else if s == EKAuthorizationStatus::Restricted {
            "restricted"
        } else if s == EKAuthorizationStatus::Denied {
            "denied"
        } else if s == EKAuthorizationStatus::FullAccess {
            "fullAccess"
        } else if s == EKAuthorizationStatus::WriteOnly {
            "writeOnly"
        } else {
            "unsupported"
        }
    }

    /// Whether a full-access request can still raise a prompt from `before`.
    ///
    /// `NotDetermined` gets the first-time prompt. `WriteOnly` gets the
    /// upgrade prompt: TN3153 ("An app with write-only access may later
    /// request full access") and the `requestFullAccessToEvents` docs ("If
    /// your app ... only has write-only access to events, you must request
    /// full access") both route write-only through this same request. The
    /// installed app sat in write-only with the card offering only "Open
    /// System Settings", because this used to return early for every status
    /// but `NotDetermined` — so the one prompt macOS would still show was
    /// never asked for. Denied and restricted never prompt again.
    pub fn can_prompt(before: EKAuthorizationStatus) -> bool {
        before == EKAuthorizationStatus::NotDetermined || before == EKAuthorizationStatus::WriteOnly
    }

    pub fn request_access_blocking() -> Result<String, String> {
        let before = status();
        if !can_prompt(before) {
            // Every request from here completes at once with the stored
            // answer, so there is nothing to wait for — the card turns a
            // denial into a link to System Settings instead.
            return Ok(status_name(before).to_string());
        }

        let (tx, rx) = mpsc::channel::<bool>();
        let caught = objc2::exception::catch(AssertUnwindSafe(move || unsafe {
            let store = EKEventStore::new();
            let block: RcBlock<dyn Fn(Bool, *mut NSError)> =
                RcBlock::new(move |granted: Bool, _error: *mut NSError| {
                    let _ = tx.send(granted.as_bool());
                });
            if objc2::available!(macos = 14.0) {
                // From write-only this is the upgrade request; macOS answers
                // at once without a prompt if it has already asked for full
                // access, and the status read below reports that.
                store.requestFullAccessToEventsWithCompletion(RcBlock::as_ptr(&block));
            } else {
                // Before macOS 14 there is no full/write-only split; this is
                // the one request that exists there (and `WriteOnly` cannot be
                // the starting status, so only `NotDetermined` reaches it).
                request_legacy(&store, RcBlock::as_ptr(&block));
            }
            // EventKit copies the block, so ours may drop here. The store is
            // returned and held until the answer arrives.
            store
        }));
        let _store = caught.map_err(|_| "EventKit refused the access request".to_string())?;

        // The boolean alone cannot distinguish "denied" from "write-only";
        // the status read afterwards can. No answer at all is reported as
        // such, never as a status: see `TIMED_OUT`.
        match rx.recv_timeout(PROMPT_WAIT) {
            Ok(_granted) => Ok(status_name(status()).to_string()),
            Err(_) => Ok(TIMED_OUT.to_string()),
        }
    }

    /// The pre-macOS-14 request, isolated so its deprecation allowance
    /// covers exactly this one call.
    #[allow(deprecated)]
    unsafe fn request_legacy(
        store: &EKEventStore,
        completion: *mut block2::DynBlock<dyn Fn(Bool, *mut NSError)>,
    ) {
        store.requestAccessToEntityType_completion(EKEntityType::Event, completion);
    }

    pub fn upcoming_events(days: u32) -> Result<Vec<CalendarEvent>, String> {
        let current = status();
        if current != EKAuthorizationStatus::FullAccess {
            return Err(format!("Calendar access is {}", status_name(current)));
        }
        let (start_secs, end_secs) = super::day_window(days);
        events_between(start_secs, end_secs)
    }

    /// The event happening about now (see `super::pick_now_event`). Reads only
    /// when access is ALREADY full: this path never raises the system prompt.
    pub fn now_event() -> Option<super::CalendarNow> {
        if status() != EKAuthorizationStatus::FullAccess {
            return None;
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        let from = (now_ms - super::NOW_LATE_MS) / 1000;
        let to = (now_ms + super::NOW_EARLY_MS) / 1000 + 1;
        let events = events_between(from, to).ok()?;
        super::pick_now_event(&events, now_ms).map(super::CalendarNow::from)
    }

    /// Every event overlapping `[start_secs, end_secs)`, sorted by start.
    pub fn events_between(start_secs: i64, end_secs: i64) -> Result<Vec<CalendarEvent>, String> {
        let current = status();
        if current != EKAuthorizationStatus::FullAccess {
            return Err(format!("Calendar access is {}", status_name(current)));
        }

        let caught = objc2::exception::catch(AssertUnwindSafe(|| unsafe {
            let store = EKEventStore::new();
            let start = NSDate::dateWithTimeIntervalSince1970(start_secs as f64);
            let end = NSDate::dateWithTimeIntervalSince1970(end_secs as f64);
            let predicate =
                store.predicateForEventsWithStartDate_endDate_calendars(&start, &end, None);
            let found = store.eventsMatchingPredicate(&predicate);

            let mut out: Vec<CalendarEvent> = Vec::new();
            for event in found.to_vec() {
                let calendar = event
                    .calendar()
                    .map(|c| c.title().to_string())
                    .unwrap_or_default();
                let location = event
                    .location()
                    .map(|l| l.to_string())
                    .filter(|l| !l.trim().is_empty());
                let id = event
                    .eventIdentifier()
                    .map(|i| i.to_string())
                    .unwrap_or_default();
                let participants = event.attendees();
                let attendees = participants.as_ref().map(|a| a.count() as u32).unwrap_or(0);
                let mut people: Vec<super::Person> = Vec::new();
                let mut declined = false;
                if let Some(list) = participants.as_ref() {
                    for p in list.to_vec() {
                        let is_current_user = p.isCurrentUser();
                        let status_declined = is_current_user
                            && p.participantStatus() == EKParticipantStatus::Declined;
                        super::fold_attendee(
                            &mut people,
                            &mut declined,
                            is_current_user,
                            status_declined,
                            || {
                                let name = p.name().map(|n| n.to_string());
                                // `-[EKParticipant URL]` is bound as non-optional and a nil
                                // would panic through the binding (failing the whole read,
                                // which also feeds the Home card), so read it nil-safely.
                                let mailto: Option<String> = {
                                    use objc2::msg_send;
                                    use objc2::runtime::AnyObject;
                                    let url_obj: *mut AnyObject = msg_send![&*p, URL];
                                    if url_obj.is_null() {
                                        None
                                    } else {
                                        let text: *mut AnyObject =
                                            msg_send![url_obj, absoluteString];
                                        if text.is_null() {
                                            None
                                        } else {
                                            Some(
                                                (&*(text as *const objc2_foundation::NSString))
                                                    .to_string(),
                                            )
                                        }
                                    }
                                };
                                (name, mailto)
                            },
                        );
                    }
                }
                let url = event
                    .URL()
                    .and_then(|u| u.absoluteString())
                    .map(|u| u.to_string())
                    .filter(|u| !u.trim().is_empty());
                let notes = event.notes().map(|n| n.to_string());
                let (call_link, call_host) = match super::extract_call_link(&[
                    url.as_deref(),
                    location.as_deref(),
                    notes.as_deref(),
                ]) {
                    Some((link, host)) => (Some(link), Some(host)),
                    None => (None, None),
                };
                out.push(CalendarEvent {
                    id,
                    title: event.title().to_string(),
                    start_ms: (event.startDate().timeIntervalSince1970() * 1000.0) as i64,
                    end_ms: (event.endDate().timeIntervalSince1970() * 1000.0) as i64,
                    all_day: event.isAllDay(),
                    calendar,
                    location,
                    attendees,
                    url,
                    people,
                    call_link,
                    call_host,
                    declined,
                });
            }
            out
        }));

        let mut events = caught.map_err(|_| "Calendar could not be read".to_string())?;
        // EventKit returns matches in no guaranteed order.
        events.sort_by_key(|e| (e.start_ms, e.end_ms));
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::{day_window, parse_range};

    #[test]
    fn day_window_starts_at_or_before_now_and_spans_the_requested_days() {
        let now = chrono::Local::now().timestamp();
        let (start, end) = day_window(1);
        assert!(start <= now, "window must include the rest of today");
        assert!(end > now, "window must reach past now");
        // A local day is 23–25 hours across DST changes.
        assert!((23 * 3600..=25 * 3600).contains(&(end - start)));

        let (start7, end7) = day_window(7);
        assert_eq!(start7, start);
        assert!(end7 - start7 >= 7 * 23 * 3600);
    }

    #[test]
    fn day_window_treats_zero_days_as_today() {
        assert_eq!(day_window(0), day_window(1));
    }

    #[test]
    fn parse_range_accepts_a_month_and_rejects_bad_windows() {
        assert!(parse_range("2026-10-01T00:00:00Z", "2026-11-12T00:00:00Z").is_ok());
        assert!(parse_range("2026-10-01T00:00:00Z", "2026-10-01T00:00:00Z").is_err());
        assert!(parse_range("2026-10-01T00:00:00Z", "2027-10-01T00:00:00Z").is_err());
        assert!(parse_range("yesterday", "2026-10-01T00:00:00Z").is_err());
    }
}

#[cfg(test)]
mod now_tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;
    const MIN: i64 = 60_000;

    fn ev(id: &str, start_min: i64, len_min: i64) -> CalendarEvent {
        CalendarEvent {
            id: id.to_string(),
            title: format!("Event {id}"),
            start_ms: NOW + start_min * MIN,
            end_ms: NOW + (start_min + len_min) * MIN,
            all_day: false,
            calendar: "Work".to_string(),
            location: None,
            attendees: 0,
            url: None,
            people: Vec::new(),
            call_link: None,
            call_host: None,
            declined: false,
        }
    }

    fn link(texts: &[Option<&str>]) -> Option<String> {
        extract_call_link(texts).map(|(l, _)| l)
    }

    #[test]
    fn meet_zoom_teams_webex_whereby_around_facetime_links_are_found() {
        let cases: [(&str, &str, &str); 8] = [
            ("Dial in at https://meet.google.com/abc-defg-hij.", "https://meet.google.com/abc-defg-hij", "meet.google.com"),
            (
                "Join Zoom Meeting\nhttps://us02web.zoom.us/j/81234567890?pwd=AbC123\n\nMeeting ID: 812 3456 7890",
                "https://us02web.zoom.us/j/81234567890?pwd=AbC123",
                "us02web.zoom.us",
            ),
            (
                "Join the meeting now <https://teams.microsoft.com/l/meetup-join/19%3ameeting_abc%40thread.v2/0?context=%7b%7d>",
                "https://teams.microsoft.com/l/meetup-join/19%3ameeting_abc%40thread.v2/0?context=%7b%7d",
                "teams.microsoft.com",
            ),
            ("https://acme.webex.com/meet/jo", "https://acme.webex.com/meet/jo", "acme.webex.com"),
            ("(https://whereby.com/acme-standup)", "https://whereby.com/acme-standup", "whereby.com"),
            ("see https://around.co/r/standup, thanks", "https://around.co/r/standup", "around.co"),
            ("https://facetime.apple.com/join#v=1&p=abcDEF&k=xyz", "https://facetime.apple.com/join#v=1&p=abcDEF&k=xyz", "facetime.apple.com"),
            ("HTTPS://Zoom.US/my/standup", "https://zoom.us/my/standup", "zoom.us"),
        ];
        for (text, want_link, want_host) in cases {
            let got =
                extract_call_link(&[Some(text)]).unwrap_or_else(|| panic!("no link in {text}"));
            assert_eq!(got.0, want_link, "{text}");
            assert_eq!(got.1, want_host, "{text}");
        }
    }

    #[test]
    fn the_url_field_is_searched_before_location_before_notes_and_non_call_links_are_skipped() {
        let got = link(&[
            Some("https://calendar.google.com/event?eid=x"),
            Some("Room 3 https://meet.google.com/aaa-bbbb-ccc"),
            Some("https://zoom.us/j/1"),
        ]);
        assert_eq!(got.as_deref(), Some("https://meet.google.com/aaa-bbbb-ccc"));
        let got = link(&[
            None,
            None,
            Some("agenda https://docs.google.com/x then https://zoom.us/j/99"),
        ]);
        assert_eq!(got.as_deref(), Some("https://zoom.us/j/99"));
        assert_eq!(link(&[None, Some(""), Some("no link here")]), None);
    }

    #[test]
    fn look_alike_pathless_insecure_and_credentialed_links_are_refused() {
        for bad in [
            "https://zoom.us.evil.com/j/1",
            "https://evilzoom.us/j/1",
            "https://meet.google.com.evil.com/abc",
            "https://notmeet.google.com/abc",
            "https://zoom.us@evil.com/j/1",
            "https://user:pw@zoom.us/j/1",
            "https://zoom.us/",
            "https://zoom.us",
            "http://zoom.us/j/1",
            "https://zoom.us:8443/j/1",
            "https://teams.microsoft.com.evil.example/l/x",
            "https://cal.com/someone",
        ] {
            assert_eq!(link(&[Some(bad)]), None, "{bad}");
        }
        assert!(link(&[Some("https://cal.com/video/abc123")]).is_some());
    }

    #[test]
    fn mailto_addresses_become_lowercase_emails_and_nothing_else_does() {
        assert_eq!(
            email_from_mailto("mailto:Ann@Example.com").as_deref(),
            Some("ann@example.com")
        );
        assert_eq!(
            email_from_mailto("MAILTO:bo@x.org?subject=hi").as_deref(),
            Some("bo@x.org")
        );
        for bad in [
            "",
            "mailto:",
            "mailto:nobody",
            "mailto:a@b@c",
            "mailto:a b@c.com",
            "https://x.com",
            "/principal/abc",
            "mailto:a@b.com,c@d.com",
        ] {
            assert_eq!(email_from_mailto(bad), None, "{bad}");
        }
    }

    #[test]
    fn people_keep_name_and_email_and_fall_back_sensibly() {
        assert_eq!(
            person_from(Some(" Ann Lee "), Some("mailto:ann@x.com")),
            Some(Person {
                name: "Ann Lee".into(),
                email: Some("ann@x.com".into())
            })
        );
        assert_eq!(
            person_from(Some("Bo"), Some("/principal/odd")),
            Some(Person {
                name: "Bo".into(),
                email: None
            })
        );
        assert_eq!(
            person_from(None, Some("mailto:cy@x.com")),
            Some(Person {
                name: "cy@x.com".into(),
                email: Some("cy@x.com".into())
            })
        );
        assert_eq!(person_from(Some("  "), None), None);
        let json = serde_json::to_value(person_from(Some("Bo"), None).unwrap()).unwrap();
        assert_eq!(json, serde_json::json!({"name": "Bo"}));
    }

    #[test]
    fn now_window_is_ten_minutes_back_and_two_forward() {
        for e in [
            ev("a", -8, 60),
            ev("b", 2, 30),
            ev("c", 0, 30),
            ev("d", -10, 60),
        ] {
            assert!(
                pick_now_event(std::slice::from_ref(&e), NOW).is_some(),
                "{}",
                e.id
            );
        }
        for e in [ev("late", -11, 60), ev("early", 5, 30)] {
            assert!(
                pick_now_event(std::slice::from_ref(&e), NOW).is_none(),
                "{}",
                e.id
            );
        }
        // Started in the window but already over.
        assert!(pick_now_event(&[ev("over", -1, 0)], NOW).is_none());
    }

    #[test]
    fn now_skips_all_day_and_declined_and_takes_the_closest_start() {
        let mut allday = ev("allday", 0, 600);
        allday.all_day = true;
        let mut declined = ev("declined", 0, 30);
        declined.declined = true;
        let far = ev("far", -8, 30);
        let near = ev("near", 1, 30);
        let evs = [allday, declined, far, near];
        assert_eq!(
            pick_now_event(&evs, NOW).map(|e| e.id.as_str()),
            Some("near")
        );
        // A tie goes to the one with a call link.
        let plain = ev("plain", 1, 30);
        let mut linked = ev("linked", 1, 30);
        linked.call_link = Some("https://meet.google.com/a-b-c".into());
        assert_eq!(
            pick_now_event(&[plain, linked], NOW).map(|e| e.id.as_str()),
            Some("linked")
        );
    }

    #[test]
    fn calendar_now_serialises_as_the_contract_says_and_omits_notes() {
        let mut e = ev("e1", 1, 30);
        e.people = vec![Person {
            name: "Ann".into(),
            email: Some("ann@x.com".into()),
        }];
        e.call_link = Some("https://zoom.us/j/1".into());
        e.call_host = Some("zoom.us".into());
        let v = serde_json::to_value(CalendarNow::from(&e)).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "eventId": "e1",
                "title": "Event e1",
                "startsAtMs": NOW + MIN,
                "endsAtMs": NOW + 31 * MIN,
                "attendees": [{"name": "Ann", "email": "ann@x.com"}],
                "callLink": "https://zoom.us/j/1",
                "callHost": "zoom.us"
            })
        );
        let v = serde_json::to_value(CalendarNow::from(&ev("e2", 1, 30))).unwrap();
        assert!(v.get("callLink").is_none() && v.get("callHost").is_none());
    }

    #[test]
    fn calendar_now_never_asks_for_access() {
        let src = include_str!("calendar.rs");
        let body = src
            .split(concat!("pub fn now_", "event()"))
            .nth(1)
            .and_then(|t| t.split("\n    }\n").next())
            .expect("now_event body");
        assert!(
            !body.contains(concat!("request_", "access")),
            "now_event must not prompt"
        );
        assert!(
            !body.contains(concat!("requestFull", "Access")),
            "now_event must not prompt"
        );
        assert!(
            body.contains("FullAccess"),
            "now_event must check for full access first"
        );
    }

    fn macos_fn_body<'a>(src: &'a str, name: &str) -> &'a str {
        let marker = format!("pub fn {name}(");
        src.split(marker.as_str())
            .nth(1)
            .and_then(|t| t.split("\n    }\n").next())
            .unwrap_or_else(|| panic!("no body for {name}"))
    }

    #[test]
    fn only_the_explicit_request_command_can_prompt_and_every_read_checks_full_access() {
        let src = include_str!("calendar.rs");
        let head = src
            .split(concat!("#[cfg(test)]", "\nmod tests"))
            .next()
            .unwrap();
        // Comments dropped, so prose that names these calls does not count.
        let code: String = head
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let prompt_calls = [
            concat!("requestAccessTo", "EntityType"),
            concat!("requestFull", "Access"),
        ];
        // The request surface: from request_access_blocking up to the first read.
        let start = code
            .find("pub fn request_access_blocking(")
            .expect("request fn");
        let end = code.find("pub fn upcoming_events(").expect("first read fn");
        assert!(start < end);
        let (before, rest) = code.split_at(start);
        let (surface, after) = rest.split_at(end - start);
        for needle in prompt_calls {
            assert!(
                surface.contains(needle),
                "{needle} should live in the request surface"
            );
            assert!(
                !before.contains(needle) && !after.contains(needle),
                "{needle} used outside the request surface"
            );
        }
        // Only the explicit `request_calendar_access` command reaches the surface.
        let outside = format!("{before}{after}");
        assert_eq!(outside.matches("request_access_blocking").count(), 1);
        assert_eq!(outside.matches("request_legacy").count(), 0);
        let command = code
            .split("pub async fn request_calendar_access")
            .nth(1)
            .and_then(|t| t.split("\n}\n").next())
            .expect("request_calendar_access body");
        assert!(command.contains("macos::request_access_blocking"));
        let macos_code = &code;
        // Every read entry point checks for full access before touching the store.
        for name in ["upcoming_events", "now_event", "events_between"] {
            let body = macos_fn_body(macos_code, name);
            assert!(
                body.contains("FullAccess"),
                "{name} must check for full access first"
            );
            assert!(!body.contains("request_access"), "{name} must not prompt");
            for needle in prompt_calls {
                assert!(!body.contains(needle), "{name} must not prompt");
            }
        }
        // The commands that read never call the request path.
        for cmd in [
            "pub async fn calendar_now",
            "pub async fn calendar_upcoming_events",
            "pub async fn calendar_events_in_range",
        ] {
            let body = code
                .split(cmd)
                .nth(1)
                .and_then(|t| t.split("\n}\n").next())
                .expect(cmd);
            assert!(!body.contains("request_access"), "{cmd} must not prompt");
        }
    }

    fn fold(rows: &[(bool, bool, &str, &str)]) -> (Vec<Person>, bool) {
        let (mut people, mut declined) = (Vec::new(), false);
        for (me, dec, name, url) in rows {
            fold_attendee(&mut people, &mut declined, *me, *dec, || {
                (
                    Some(name.to_string()).filter(|n| !n.is_empty()),
                    Some(url.to_string()).filter(|u| !u.is_empty()),
                )
            });
        }
        (people, declined)
    }

    #[test]
    fn the_owner_is_never_listed_and_a_declined_owner_sets_the_flag() {
        let (people, declined) = fold(&[
            (true, false, "Me", "mailto:me@x.com"),
            (false, false, "Ann", "mailto:ann@x.com"),
        ]);
        assert!(!declined);
        assert_eq!(people.len(), 1);
        assert_eq!(people[0].name, "Ann");
        let (people, declined) = fold(&[
            (true, true, "Me", "mailto:me@x.com"),
            (false, false, "Ann", "mailto:ann@x.com"),
        ]);
        assert!(declined);
        assert_eq!(people.len(), 1);
        // Another attendee declining does not mark the owner declined.
        let (_, declined) = fold(&[(false, true, "Ann", "mailto:ann@x.com")]);
        assert!(!declined);
    }

    #[test]
    fn attendees_are_capped_at_fifty_and_later_rows_are_not_even_read() {
        let mut people = Vec::new();
        let mut declined = false;
        let mut read = 0;
        for i in 0..(MAX_PEOPLE + 10) {
            fold_attendee(&mut people, &mut declined, false, false, || {
                read += 1;
                (Some(format!("P{i}")), Some(format!("mailto:p{i}@x.com")))
            });
        }
        assert_eq!(people.len(), MAX_PEOPLE);
        assert_eq!(read, MAX_PEOPLE);
        // The owner row after the cap is still seen (declined must not be lost).
        fold_attendee(&mut people, &mut declined, true, true, || {
            panic!("the owner is never read")
        });
        assert!(declined);
        assert_eq!(people.len(), MAX_PEOPLE);
    }

    #[test]
    fn a_missing_url_or_name_still_gives_a_sensible_row_and_nothing_gives_none() {
        let (people, _) = fold(&[(false, false, "Bo", "")]);
        assert_eq!(
            people,
            vec![Person {
                name: "Bo".into(),
                email: None
            }]
        );
        let (people, _) = fold(&[(false, false, "", "mailto:cy@x.com")]);
        assert_eq!(people[0].email.as_deref(), Some("cy@x.com"));
        let (people, _) = fold(&[(false, false, "", "")]);
        assert!(people.is_empty());
    }

    #[test]
    fn hostile_notes_are_scanned_in_bounded_time_with_a_bounded_result() {
        // 1 MB of back-to-back schemes with no whitespace: the old scan was quadratic.
        let hostile = "https://".repeat(128 * 1024);
        assert!(hostile.len() >= 1_000_000);
        let started = std::time::Instant::now();
        assert_eq!(extract_call_link(&[Some(&hostile)]), None);
        // One long candidate, and a long candidate hiding a real link behind it.
        let long = format!("https://{}", "a".repeat(1_000_000));
        assert_eq!(extract_call_link(&[Some(&long)]), None);
        let nested = format!(
            "https://x.com/?{} https://zoom.us/j/1",
            "q=https://".repeat(100_000)
        );
        let _ = extract_call_link(&[Some(&nested)]);
        let many = "https://x.example/a ".repeat(50_000);
        assert_eq!(
            extract_call_link(&[Some(&many), Some(&many), Some(&many)]),
            None
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "took {:?}",
            started.elapsed()
        );
        // A returned link is always bounded.
        let padded = format!("{} https://zoom.us/j/42", "x ".repeat(10_000));
        let got = extract_call_link(&[Some(&padded)]).expect("link inside the scanned prefix");
        assert!(got.0.len() <= MAX_CANDIDATE_BYTES);
    }

    #[test]
    fn the_scan_stops_at_its_byte_and_candidate_limits() {
        // A link after MAX_SCAN_BYTES of filler is not looked for.
        let late = format!(
            "{} https://zoom.us/j/1",
            "a ".repeat(MAX_SCAN_BYTES / 2 + 10)
        );
        assert_eq!(extract_call_link(&[Some(&late)]), None);
        // A link after more than MAX_CANDIDATES non-call links is not looked for.
        let crowded = format!(
            "{} https://zoom.us/j/1",
            "https://x.example/a ".repeat(MAX_CANDIDATES)
        );
        assert_eq!(extract_call_link(&[Some(&crowded)]), None);
        let ok = format!(
            "{} https://zoom.us/j/1",
            "https://x.example/a ".repeat(MAX_CANDIDATES - 1)
        );
        assert!(extract_call_link(&[Some(&ok)]).is_some());
        // A candidate over the length cap is skipped; one at the cap is parsed.
        let over = format!("https://zoom.us/j/{}", "1".repeat(MAX_CANDIDATE_BYTES));
        assert_eq!(extract_call_link(&[Some(&over)]), None);
        let under = format!("https://zoom.us/j/{}", "1".repeat(MAX_CANDIDATE_BYTES - 40));
        assert!(extract_call_link(&[Some(&under)]).is_some());
        // Multi-byte text around the cut must not panic.
        let multibyte = "é".repeat(MAX_SCAN_BYTES);
        assert_eq!(extract_call_link(&[Some(&multibyte)]), None);
        let tail = format!("{}https://zoom.us/j/1", "日".repeat(MAX_CANDIDATE_BYTES));
        let _ = extract_call_link(&[Some(&tail)]);
    }

    #[test]
    fn a_link_straddling_the_scan_cut_is_dropped_not_returned_truncated() {
        let full = "https://zoom.us/j/1234567890";
        // The cut falls in the middle of the link: "https://zoom.us/j/12" would be wrong.
        let pad = "a ".repeat((MAX_SCAN_BYTES - 20) / 2);
        let pad_len = pad.len();
        assert!(pad_len + 20 < MAX_SCAN_BYTES + full.len());
        let text = format!("{pad}{}{}", " ".repeat(MAX_SCAN_BYTES - 20 - pad_len), full);
        assert_eq!(text.len(), MAX_SCAN_BYTES - 20 + full.len());
        assert_eq!(
            extract_call_link(&[Some(&text)]),
            None,
            "truncated link must not be returned"
        );
        // The same link ending exactly at the cut with whitespace after it is complete.
        let exact = format!("{}{} tail", " ".repeat(MAX_SCAN_BYTES - full.len()), full);
        assert_eq!(
            extract_call_link(&[Some(&exact)]).map(|l| l.0),
            Some("https://zoom.us/j/1234567890".to_string())
        );
        // A link wholly before the cut still comes back whole.
        let early = format!("{full} {}", "a ".repeat(MAX_SCAN_BYTES));
        assert_eq!(
            extract_call_link(&[Some(&early)]).map(|l| l.0),
            Some(full.to_string())
        );
        // A text that is shorter than the cut and ends with the link is fine.
        assert!(extract_call_link(&[Some(full)]).is_some());
    }

    #[test]
    fn help_download_and_marketing_pages_on_a_call_host_are_not_call_links() {
        for bad in [
            "https://zoom.us/download",
            "https://support.zoom.us/hc/en-us/articles/1",
            "https://www.zoom.com/en/products/",
            "https://help.webex.com/en-us/article/x",
            "https://www.daily.co/pricing",
            "https://teams.microsoft.com/downloads",
            "https://teams.live.com/",
        ] {
            assert_eq!(link(&[Some(bad)]), None, "{bad}");
        }
        for good in [
            "https://zoom.us/j/81234567890",
            "https://acme.zoom.us/my/standup",
            "https://us02web.zoom.us/wc/join/123",
            "https://teams.microsoft.com/l/meetup-join/19%3ax/0",
            "https://teams.microsoft.com/meet/123456",
            "https://teams.live.com/meet/9876",
            "https://meet.google.com/abc-defg-hij",
            "https://acme.webex.com/meet/jo",
            "https://acme.daily.co/room",
        ] {
            assert!(link(&[Some(good)]).is_some(), "{good}");
        }
    }
}
