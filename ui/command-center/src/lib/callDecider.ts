/**
 * callDecider — the one place the call-detection rules live (design
 * docs/design/MEETINGS_CALL_DETECTION_DESIGN_2026-11-18.md §3; tech §1.4, §2.5).
 *
 * Rust sends raw facts (which tab or app is on the microphone); the Decider turns facts
 * plus the calendar plus the owner's refusals into AT MOST ONE offer and says which one
 * surface carries it. It never starts anything: the offer's button only opens Start.
 *
 * Pure: no React, no Tauri, no clock of its own. Every transition takes `now`, so the
 * design's timings (2 s to qualify, 8 s to let go, 6 s receipt, 8 s countdown) are tested
 * with plain numbers. `reduce` applies one action; `decide` reads the result; `nextWakeAt`
 * says when something will change without any new fact, so the host owns one timer.
 *
 * The input types are the Decider's OWN; `lib/callDetect.ts` maps the shell's contract
 * onto them, so a contract change touches the adapter and nothing here.
 */

// ── Inputs ───────────────────────────────────────────────────────────────────

export type CaptureState = 'none' | 'active' | 'muted';
/** An app other than Permagent that is on the microphone. `browser` apps need a calendar link. */
export interface AppOnMic { bundleId: string; name: string; browser: boolean }
export interface TabMeta { webviewId: string; url: string; title: string }
export interface CalPerson { name: string; email: string | null }
export interface CalEvent {
  id: string; title: string; startMs: number; endMs: number;
  /** Host of the call link found in the event, when there is one (`meet.google.com`). */
  callHost: string | null;
  hasCallLink: boolean;
  people: CalPerson[];
}
export interface NeverEntry { kind: 'host' | 'app'; id: string; label: string }

/** The fixed durations (design §3). Starting values, tuned by feel on real calls. */
export const T = {
  /** Unbroken use of the microphone before an offer. */
  qualifyMs: 2000,
  /** An offer outlives the microphone by this long (a reload releases it for a moment). */
  letGoMs: 8000,
  receiptMs: 6000,
  neverNoteMs: 3000,
  tabGraceMs: 8000,
  appGraceMs: 4000,
  countdownMs: 8000,
  /** The line must be readable within this long of the tab closing, or the close is never acted on. */
  seeMs: 1000,
  /** Start pressed by hand binds to a call seen this recently. */
  recentMs: 6000,
  calBeforeMs: 2 * 60_000,
  calAfterMs: 10 * 60_000,
  /** Window used to match an event to a call. */
  matchMs: 10 * 60_000,
} as const;

// ── Hosts ────────────────────────────────────────────────────────────────────

interface HostRule { host: string; suffix?: boolean; path?: string; name: string | null }
/** Tech §1.4. `name` is the fixed display table (design §2); null = a call host with no display name. */
const HOSTS: HostRule[] = [
  { host: 'meet.google.com', name: 'Google Meet' },
  { host: 'zoom.us', suffix: true, name: 'Zoom' },
  { host: 'zoom.com', name: 'Zoom' },
  { host: 'teams.microsoft.com', name: 'Teams' },
  { host: 'teams.live.com', name: 'Teams' },
  { host: 'teams.cloud.microsoft', name: 'Teams' },
  { host: 'teams.microsoft.us', suffix: true, name: 'Teams' },
  { host: 'whereby.com', suffix: true, name: 'Whereby' },
  { host: 'webex.com', suffix: true, name: 'Webex' },
  { host: 'app.slack.com', name: 'Slack' },
  { host: 'discord.com', path: '/channels/', name: 'Discord' },
  { host: 'meet.jit.si', name: null },
  { host: '8x8.vc', suffix: true, name: null },
  { host: 'daily.co', suffix: true, name: null },
  { host: 'gather.town', suffix: true, name: null },
  { host: 'riverside.fm', name: null },
  { host: 'around.co', name: null },
  { host: 'cal.com', path: '/video/', name: null },
  { host: 'facebook.com', path: '/messenger', name: null },
];

/** The host of a URL, lower case, without `www.`; null for anything that is not a web page. */
export function hostOf(url: string): string | null {
  try {
    const u = new URL(url);
    if (u.protocol !== 'https:' && u.protocol !== 'http:') return null;
    return u.hostname.toLowerCase().replace(/^www\./, '') || null;
  } catch { return null; }
}

/** Is this host (or a parent of it) the one `id`? */
export function hostMatches(host: string, id: string): boolean {
  const h = host.toLowerCase(); const i = id.toLowerCase();
  return h === i || h.endsWith(`.${i}`);
}

/** `known` is a call host from the table; `name` is the display name when the table has one. */
export function classifyUrl(url: string): { host: string | null; known: boolean; name: string | null } {
  const host = hostOf(url);
  if (!host) return { host: null, known: false, name: null };
  let path = '/';
  try { path = new URL(url).pathname; } catch { /* host alone is enough */ }
  for (const r of HOSTS) {
    const hit = r.suffix ? hostMatches(host, r.host) : host === r.host;
    if (hit && (!r.path || path.startsWith(r.path))) return { host, known: true, name: r.name };
  }
  return { host, known: false, name: null };
}

const SITE_WORDS = /^(google meet|meet|zoom|microsoft teams|teams|whereby|webex|cisco webex|slack|discord)$/i;
const MEETING_CODE = /^[a-z]{3}-[a-z]{4}-[a-z]{3}$/i;

/** The tab's title without its site suffix (`Standup - Google Meet` -> `Standup`), or null when
 *  nothing meaningful is left (empty, a meeting code, or just the host). */
export function cleanTabTitle(rawTitle: string, host: string | null): string | null {
  // A page controls its title: drop control, zero-width and bidi-override characters before it goes anywhere.
  const title = rawTitle.replace(/[\u0000-\u001f\u007f-\u009f\u200b-\u200f\u2028-\u202e\u2060-\u2069\ufeff]/g, ' ').replace(/\s+/g, ' ').trim();
  const parts = title.split(/\s+[-–—|·]\s+/).map(s => s.trim()).filter(Boolean);
  const kept = parts.filter(p => !SITE_WORDS.test(p) && !(host && hostMatches(p.toLowerCase(), host)));
  const out = kept.join(' - ').trim();
  if (!out || MEETING_CODE.test(out) || (host && out.toLowerCase() === host)) return null;
  return out;
}

// ── State ────────────────────────────────────────────────────────────────────

interface Track {
  capturing: boolean;
  /** Start of the current unbroken stretch. */
  since: number | null;
  /** Reached `qualifyMs` once in this session: the offer may show and stays through the grace. */
  qualified: boolean;
  /** Last moment this was known to be on the microphone. */
  lastOn: number;
  /** Counts a separate call; survives a reload (gap shorter than `letGoMs`). */
  session: number;
  cam: boolean;
  mic: boolean;
  name: string;
  browser: boolean;
  /** How long after the last fact it is forgotten (tabs: Rust's own 8 s grace already ran, so this is only a backstop). */
  letGo: number;
}

export type Binding =
  | { kind: 'tab'; webviewId: string; host: string | null }
  | { kind: 'app'; bundleId: string; name: string };

export interface Offer {
  /** Every identifier this call is known by; a dismissal of any one covers the call. */
  keys: string[];
  kind: 'tab' | 'app';
  webviewId?: string;
  bundleId?: string;
  host: string | null;
  /** Site or app name from the fixed table / macOS; null reads as "A call in this tab" / "A call". */
  name: string | null;
  line1: string;
  event: CalEvent | null;
  /** Never-for target. */
  never: NeverEntry;
  tabTitle: string;
  binding: Binding;
}

export interface Env {
  buildVisible: boolean;
  /** Webview id of the active tab of a visible Browser; null when none. */
  activeWebviewId: string | null;
  appFrontmost: boolean;
  railOpen: boolean;
  railFits: boolean;
  /** The live panel is on screen where the owner can read it (see `panelVisibleFor`). */
  panelVisible: boolean;
  /** No meeting is recording, paused, saving or starting. */
  recorderIdle: boolean;
  /** The Start popover is open (its Start is the one filled accent, so `Take notes` steps back). */
  startOpen: boolean;
  /** The menu bar surface exists. Until it does, a backgrounded Permagent shows the rail's. */
  menuBarBuilt: boolean;
}

export interface Config { enabled: boolean; never: NeverEntry[]; offerSeen: boolean }

interface Receipt { offer: Offer; phase: 'declined' | 'never'; until: number }
interface MeetingWatch { seen: boolean; lastOnMic: number; tabClosedAt: number | null; countdownFrom: number | null; endIssued: boolean }

export interface DeciderState {
  tabs: Record<string, Track>;
  apps: Record<string, Track>;
  nextSession: number;
  tabMeta: Record<string, TabMeta>;
  events: CalEvent[];
  dismissed: string[];
  receipt: Receipt | null;
  binding: Binding | null;
  watch: MeetingWatch;
  env: Env;
  config: Config;
}

const WATCH0: MeetingWatch = { seen: false, lastOnMic: 0, tabClosedAt: null, countdownFrom: null, endIssued: false };
export const ENV0: Env = { buildVisible: false, activeWebviewId: null, appFrontmost: true, railOpen: true, railFits: true, panelVisible: false, recorderIdle: true, startOpen: false, menuBarBuilt: false };

export function initialState(config?: Partial<Config>): DeciderState {
  return {
    tabs: {}, apps: {}, nextSession: 1, tabMeta: {}, events: [], dismissed: [], receipt: null,
    binding: null, watch: WATCH0, env: ENV0,
    config: { enabled: true, never: [], offerSeen: false, ...config },
  };
}

// ── Actions ──────────────────────────────────────────────────────────────────

export type Action =
  /** A tab's capture session began or changed (`call_signal`). `sinceMs` is the session's id. */
  | { type: 'signal'; now: number; webviewId: string; mic: CaptureState; cam: CaptureState; sinceMs: number }
  /** A tab's session ended (`call_signal_cleared`). `ended` already waited out the 8 s grace. */
  | { type: 'cleared'; now: number; webviewId: string; reason: 'ended' | 'closed' | 'gone' }
  /** Dismissed before this window mounted (Rust remembers it); no note is shown. */
  | { type: 'markDismissed'; now: number; keys: string[] }
  | { type: 'apps'; now: number; apps: AppOnMic[] }
  | { type: 'tabMeta'; now: number; tabs: TabMeta[] }
  | { type: 'calendar'; now: number; events: CalEvent[] }
  | { type: 'env'; now: number; env: Partial<Env> }
  | { type: 'config'; now: number; config: Partial<Config> }
  | { type: 'tick'; now: number }
  | { type: 'dismiss'; now: number; offer: Offer }
  | { type: 'never'; now: number }
  | { type: 'bind'; now: number; binding: Binding | null }
  | { type: 'bindRecent'; now: number }
  | { type: 'tabClosed'; now: number; webviewId: string }
  | { type: 'keep'; now: number }
  | { type: 'endIssued'; now: number }
  | { type: 'unbind'; now: number };

const offerKeyOf = (kind: 'tab' | 'app', id: string, session: number) => `${kind}:${id}:${session}`;
/** The key of one call in one tab (the shell's `sinceMs` is the session's id). */
export const tabOfferKey = (webviewId: string, sinceMs: number): string => offerKeyOf('tab', webviewId, sinceMs);
const eventKey = (e: CalEvent) => `event:${e.id}:${e.startMs}`;

function blank(name: string, browser: boolean, letGo: number = T.letGoMs): Track {
  return { capturing: false, since: null, qualified: false, lastOn: 0, session: 0, cam: false, mic: false, name, browser, letGo };
}

/** Time-driven transitions only: qualify, let go. Pure copy. */
function settle(s: DeciderState, now: number): DeciderState {
  let tabs = s.tabs; let apps = s.apps; let changed = false;
  const step = (m: Record<string, Track>): Record<string, Track> => {
    const out: Record<string, Track> = {};
    for (const [id, t0] of Object.entries(m)) {
      let t = t0;
      if (t.capturing) {
        if (t.lastOn !== now) t = { ...t, lastOn: now };
        if (!t.qualified && t.since !== null && now - t.since >= T.qualifyMs) t = { ...t, qualified: true };
      } else if (now - t.lastOn >= t.letGo) { changed = true; continue; }
      if (t !== t0) changed = true;
      out[id] = t;
    }
    return out;
  };
  tabs = step(s.tabs); apps = step(s.apps);
  let next = changed ? { ...s, tabs, apps } : s;
  // Receipt expiry.
  if (next.receipt && now >= next.receipt.until) next = { ...next, receipt: null };
  // The bound call's own timeline.
  const w = next.watch;
  if (next.binding) {
    const on = isBound(next, next.binding);
    let nw = w;
    if (on) nw = { ...nw, seen: true, lastOnMic: now };
    if (nw.tabClosedAt !== null && !nw.endIssued) {
      // A close the owner could not see never ends the meeting later (design 3.6): the line must be readable within
      // `seeMs` of the close, or the close is dropped and "the call looks over" takes its place.
      const age = now - nw.tabClosedAt;
      if (next.env.panelVisible) {
        // Started within `seeMs` of the close, it runs while the line stays on screen; started later, it never starts.
        if (nw.countdownFrom === null) nw = age <= T.seeMs ? { ...nw, countdownFrom: now } : { ...nw, tabClosedAt: null };
      } else if (age > T.seeMs) nw = { ...nw, tabClosedAt: null, countdownFrom: null };
      else if (nw.countdownFrom !== null) nw = { ...nw, countdownFrom: null };
    }
    if (nw !== w) next = { ...next, watch: nw };
  }
  return next;
}

function isBound(s: DeciderState, b: Binding): boolean {
  return b.kind === 'tab' ? Boolean(s.tabs[b.webviewId]?.capturing) : Boolean(s.apps[b.bundleId]?.capturing);
}

/** Apply one action. `now` is always the action's own time. */
/** Apply one action, then settle (so a state the action just made due, like the countdown's start, is stored at once). */
export function reduce(prev: DeciderState, a: Action): DeciderState { return settle(apply(prev, a), a.now); }

function apply(prev: DeciderState, a: Action): DeciderState {
  let s = settle(prev, a.now);
  switch (a.type) {
    case 'tick': return s;
    case 'signal': {
      const on = a.mic !== 'none' || a.cam !== 'none';
      const t = s.tabs[a.webviewId];
      const same = t && t.session === a.sinceMs;
      const base: Track = same ? t : blank('', false, T.letGoMs + 2000);
      const tabs = { ...s.tabs, [a.webviewId]: {
        ...base, session: a.sinceMs, capturing: on, since: on ? (same && t.capturing ? t.since : a.sinceMs) : null,
        // Both off inside Rust's grace: still the same call until `cleared` arrives.
        lastOn: a.now, mic: (same && t.mic) || a.mic !== 'none', cam: (same && t.cam) || a.cam !== 'none',
        qualified: same ? t.qualified : false,
      } };
      return { ...s, tabs };
    }
    case 'cleared': {
      const t = s.tabs[a.webviewId];
      const tabs = { ...s.tabs }; delete tabs[a.webviewId];
      let watch = s.watch;
      if (s.binding?.kind === 'tab' && s.binding.webviewId === a.webviewId && t) {
        // `ended` has waited out the grace already: "the call looks over" may show at once.
        // `closed`/`gone` count from now (a vanished tab gets the UI's own grace).
        watch = { ...watch, lastOnMic: a.reason === 'ended' ? a.now - T.tabGraceMs : a.now };
      }
      return { ...s, tabs, watch };
    }
    case 'markDismissed': return { ...s, dismissed: [...new Set([...s.dismissed, ...a.keys])] };
    case 'apps': {
      const apps = { ...s.apps };
      const seen = new Set<string>();
      for (const x of a.apps) {
        seen.add(x.bundleId);
        const t = apps[x.bundleId];
        if (!t) { apps[x.bundleId] = { ...blank(x.name, x.browser), capturing: true, since: a.now, lastOn: a.now, session: s.nextSession }; s = { ...s, nextSession: s.nextSession + 1 }; }
        else apps[x.bundleId] = { ...t, name: x.name, browser: x.browser, capturing: true, since: t.capturing ? t.since : a.now, lastOn: a.now };
      }
      for (const [id, t] of Object.entries(apps)) if (!seen.has(id) && t.capturing) apps[id] = { ...t, capturing: false, since: null, lastOn: a.now };
      return { ...s, apps };
    }
    case 'tabMeta': return { ...s, tabMeta: Object.fromEntries(a.tabs.map(t => [t.webviewId, t])) };
    case 'calendar': return { ...s, events: a.events };
    case 'env': return { ...s, env: { ...s.env, ...a.env } };
    case 'config': return { ...s, config: { ...s.config, ...a.config } };
    case 'dismiss':
      return { ...s, dismissed: [...new Set([...s.dismissed, ...a.offer.keys])], receipt: { offer: a.offer, phase: 'declined', until: a.now + T.receiptMs } };
    case 'never': {
      if (!s.receipt) return s;
      const n = s.receipt.offer.never;
      const never = s.config.never.some(x => x.kind === n.kind && x.id === n.id) ? s.config.never : [...s.config.never, n];
      return { ...s, config: { ...s.config, never }, receipt: { ...s.receipt, phase: 'never', until: a.now + T.neverNoteMs } };
    }
    case 'bind': {
      if (!a.binding) return { ...s, binding: null, watch: WATCH0 };
      const on = isBound(s, a.binding);
      return { ...s, binding: a.binding, watch: { ...WATCH0, seen: on, lastOnMic: on ? a.now : 0 }, receipt: null };
    }
    case 'bindRecent': {
      // A hand-pressed Start binds to the call that was on the microphone moments ago.
      let best: { b: Binding; at: number } | null = null;
      for (const [id, t] of Object.entries(s.tabs)) {
        if (!t.qualified || a.now - t.lastOn > T.recentMs) continue;
        const c = classifyUrl(s.tabMeta[id]?.url ?? '');
        if (c.host && neverListed(s.config, 'host', c.host)) continue; // a call told to stay quiet is not bound either
        if (!c.known && !t.cam && !(t.mic && hasLinkEvent(s, a.now))) continue;
        if (!best || t.lastOn > best.at) best = { b: { kind: 'tab', webviewId: id, host: c.host }, at: t.lastOn };
      }
      if (!best) for (const [id, t] of Object.entries(s.apps)) {
        if (!t.qualified || a.now - t.lastOn > T.recentMs || neverListed(s.config, 'app', id) || (t.browser && !hasLinkEvent(s, a.now))) continue;
        if (!best || t.lastOn > best.at) best = { b: { kind: 'app', bundleId: id, name: t.name }, at: t.lastOn };
      }
      return best ? apply(s, { type: 'bind', now: a.now, binding: best.b }) : { ...s, binding: null, watch: WATCH0 };
    }
    case 'tabClosed': {
      if (s.binding?.kind !== 'tab' || s.binding.webviewId !== a.webviewId || s.watch.tabClosedAt !== null || !s.watch.seen) return s;
      return { ...s, watch: { ...s.watch, tabClosedAt: a.now } };
    }
    case 'keep': return { ...s, binding: null, watch: WATCH0 };
    case 'endIssued': return { ...s, watch: { ...s.watch, endIssued: true } };
    case 'unbind': return { ...s, binding: null, watch: WATCH0 };
  }
}

// ── Reading ──────────────────────────────────────────────────────────────────

export type Surface = 'tab-strip' | 'rail-block' | 'rail-dot' | 'menu-bar';

export interface Hint { code: 'tab-closed' | 'call-over'; seconds?: number }

export interface Decision {
  offer: Offer | null;
  surface: Surface | null;
  /** Declined or "never" note, in the surface the offer was in; null for the menu bar (no note there). */
  receipt: { offer: Offer; phase: 'declined' | 'never'; surface: Exclude<Surface, 'menu-bar'> } | null;
  /** Per tab: `call` while something in it uses the microphone, `notes` while notes are taken on it. */
  glyphs: Record<string, 'call' | 'notes'>;
  /** The calendar's quiet line under Record (2 minutes before to 10 after), only when nothing else speaks. */
  calendarLine: { event: CalEvent } | null;
  hint: Hint | null;
  /** Counting down reached zero while the line was on screen: end the meeting now. */
  endMeeting: boolean;
  /** The caption's first-ever wording applies. */
  firstOffer: boolean;
}

export function inEventWindow(e: CalEvent, now: number): boolean {
  return e.hasCallLink && now >= e.startMs - T.calBeforeMs && now < e.startMs + T.calAfterMs && e.endMs > now;
}

function hasLinkEvent(s: DeciderState, now: number): boolean {
  return s.events.some(e => e.hasCallLink && Math.abs(e.startMs - now) < T.matchMs && e.endMs > now);
}

/** The event this call belongs to: only an event with a call link counts (design 3.5). One whose link is to the same
 *  host comes first, then any link, then the nearest. An event whose link is to a different host does not rename a call
 *  on a known call host; for an unknown host (`anyHost`) the link's host cannot be compared, so it is not. */
export function matchEvent(events: CalEvent[], host: string | null, now: number, anyHost = false): CalEvent | null {
  const ok = events.filter(e => e.hasCallLink && Math.abs(e.startMs - now) < T.matchMs && e.endMs > now
    && (anyHost || !(e.callHost && host && !hostMatches(host, e.callHost) && !hostMatches(e.callHost, host))));
  const rank = (e: CalEvent) => (e.callHost && host && hostMatches(host, e.callHost) ? 0 : 1);
  return ok.sort((x, y) => rank(x) - rank(y) || Math.abs(x.startMs - now) - Math.abs(y.startMs - now))[0] ?? null;
}

function neverListed(cfg: Config, kind: 'host' | 'app', id: string): boolean {
  return cfg.never.some(n => n.kind === kind && (kind === 'host' ? hostMatches(id, n.id) : n.id === id));
}

function tabOffer(s: DeciderState, id: string, t: Track, now: number): Offer | null {
  const meta = s.tabMeta[id];
  if (!meta) return null;
  const c = classifyUrl(meta.url);
  if (!c.host || neverListed(s.config, 'host', c.host)) return null;
  const ev = matchEvent(s.events, c.host, now, !c.known);
  // Another host is a call with the camera on, or with the microphone while a call-link event is near (any host).
  const probable = t.cam || (t.mic && hasLinkEvent(s, now));
  if (!c.known && !probable) return null; // a page that listens and is not a call: the glyph only
  const keys = [offerKeyOf('tab', id, t.session), ...(ev ? [eventKey(ev)] : [])];
  const line1 = ev ? ev.title : c.name ? `${c.name} call` : 'A call in this tab';
  return {
    keys, kind: 'tab', webviewId: id, host: c.host, name: c.name, line1, event: ev,
    never: { kind: 'host', id: c.host, label: c.host }, tabTitle: meta.title,
    binding: { kind: 'tab', webviewId: id, host: c.host },
  };
}

function appOffer(s: DeciderState, id: string, t: Track, now: number): Offer | null {
  if (neverListed(s.config, 'app', id)) return null;
  const ev = matchEvent(s.events, null, now);
  if (t.browser && ev?.hasCallLink !== true) return null; // a browser on the microphone is a call only with a link
  // A browser's WebKit rows are Permagent's own tabs when one of them is capturing (tech §1.3).
  if (t.browser && Object.values(s.tabs).some(x => x.capturing)) return null;
  const keys = [offerKeyOf('app', id, t.session), ...(ev ? [eventKey(ev)] : [])];
  return {
    keys, kind: 'app', bundleId: id, host: null, name: t.name, line1: ev ? ev.title : `${t.name} call`, event: ev,
    never: { kind: 'app', id, label: t.name }, tabTitle: '',
    binding: { kind: 'app', bundleId: id, name: t.name },
  };
}

/** The surface that carries an offer (design §3.1): first match wins. */
export function pickSurface(offer: Offer, env: Env): Surface {
  if (offer.kind === 'tab' && env.appFrontmost && env.buildVisible && env.activeWebviewId !== null && env.activeWebviewId === offer.webviewId) return 'tab-strip';
  // Not in front: the menu bar, once it exists; until then the rail (which is where the owner lands on return).
  if (!env.appFrontmost && env.menuBarBuilt) return 'menu-bar';
  return env.railOpen && env.railFits ? 'rail-block' : 'rail-dot';
}

const isDismissed = (s: DeciderState, o: Offer) => o.keys.some(k => s.dismissed.includes(k));

/** The call's grace before "the call looks over": 8 s for a tab, 4 s for an app. */
const graceOf = (b: Binding) => (b.kind === 'tab' ? T.tabGraceMs : T.appGraceMs);

export function decide(prev: DeciderState, now: number): Decision {
  const s = settle(prev, now);
  const none: Decision = { offer: null, surface: null, receipt: null, glyphs: {}, calendarLine: null, hint: null, endMeeting: false, firstOffer: !s.config.offerSeen };
  if (!s.config.enabled) return none;

  // Glyphs: anything on the microphone in a tab, except what the owner told us to stay quiet about.
  const glyphs: Record<string, 'call' | 'notes'> = {};
  for (const [id, t] of Object.entries(s.tabs)) {
    const host = classifyUrl(s.tabMeta[id]?.url ?? '').host;
    if (!host || neverListed(s.config, 'host', host)) continue; // unknown host: stay quiet
    if (t.capturing || now - t.lastOn < t.letGo) glyphs[id] = 'call';
  }
  if (s.binding?.kind === 'tab' && !s.env.recorderIdle) glyphs[s.binding.webviewId] = 'notes';

  // The bound call's hints.
  let hint: Hint | null = null; let endMeeting = false;
  if (s.binding && !s.env.recorderIdle) {
    const w = s.watch;
    if (w.countdownFrom !== null && !w.endIssued) {
      const left = T.countdownMs - (now - w.countdownFrom);
      if (left <= 0) endMeeting = true; else hint = { code: 'tab-closed', seconds: Math.ceil(left / 1000) };
    } else if (w.tabClosedAt === null && w.seen && !isBound(s, s.binding) && now - w.lastOnMic >= graceOf(s.binding)) {
      hint = { code: 'call-over' };
    }
  }

  // No offer while a meeting exists, and none while the sound gate is closed (the host folds it into recorderIdle).
  let offer: Offer | null = null;
  if (s.env.recorderIdle) {
    const cands: Array<{ o: Offer; rank: number; since: number }> = [];
    for (const [id, t] of Object.entries(s.tabs)) {
      if (!t.qualified) continue;
      const o = tabOffer(s, id, t, now);
      if (o && !isDismissed(s, o)) cands.push({ o, rank: s.env.activeWebviewId === id ? 0 : 1, since: t.since ?? t.lastOn });
    }
    for (const [id, t] of Object.entries(s.apps)) {
      if (!t.qualified) continue;
      const o = appOffer(s, id, t, now);
      if (o && !isDismissed(s, o)) cands.push({ o, rank: 2, since: t.since ?? t.lastOn });
    }
    cands.sort((a, b) => a.rank - b.rank || a.since - b.since);
    offer = cands[0]?.o ?? null;
  }

  let receipt: Decision['receipt'] = null;
  if (s.receipt && s.env.recorderIdle) {
    const sf = pickSurface(s.receipt.offer, s.env);
    if (sf !== 'menu-bar') receipt = { offer: s.receipt.offer, phase: s.receipt.phase, surface: sf };
  }
  if (receipt) offer = null; // the note replaces the offer in place; never both

  const surface = offer ? pickSurface(offer, s.env) : null;
  let calendarLine: Decision['calendarLine'] = null;
  if (s.env.recorderIdle && !offer && !receipt) {
    const e = s.events.filter(x => inEventWindow(x, now)).sort((a, b) => Math.abs(a.startMs - now) - Math.abs(b.startMs - now))[0];
    if (e && !s.dismissed.includes(eventKey(e))) calendarLine = { event: e };
  }
  return { offer, surface, receipt, glyphs, calendarLine, hint, endMeeting, firstOffer: !s.config.offerSeen };
}

/** The next moment something changes by itself (a timer), or null. */
export function nextWakeAt(prev: DeciderState, now: number): number | null {
  const s = settle(prev, now);
  const at: number[] = [];
  for (const t of [...Object.values(s.tabs), ...Object.values(s.apps)]) {
    if (t.capturing && !t.qualified && t.since !== null) at.push(t.since + T.qualifyMs);
    if (!t.capturing) at.push(t.lastOn + t.letGo);
  }
  if (s.receipt) at.push(s.receipt.until);
  if (s.binding && !s.env.recorderIdle) {
    const w = s.watch;
    if (w.countdownFrom !== null && !w.endIssued) {
      const el = now - w.countdownFrom;
      at.push(el >= T.countdownMs ? now : w.countdownFrom + (Math.floor(el / 1000) + 1) * 1000);
    } else if (w.tabClosedAt === null && w.seen && !isBound(s, s.binding)) at.push(w.lastOnMic + graceOf(s.binding));
    if (w.tabClosedAt !== null && !w.endIssued) at.push(w.tabClosedAt + T.seeMs + 1);
  }
  for (const e of s.events) {
    for (const edge of [e.startMs - T.calBeforeMs, e.startMs + T.calAfterMs, e.startMs - T.matchMs, e.startMs + T.matchMs, e.endMs]) at.push(edge);
  }
  const future = at.filter(x => x > now);
  return future.length ? Math.min(...future) : null;
}

// ── Handing the offer to Start (design §3.8) ─────────────────────────────────

export interface StartPrefill {
  /** The popover's heading and the one line under it. */
  heading: string;
  sub: string;
  /** Null: leave the automatic title. */
  title: string | null;
  people: { displayName: string; email: string | null }[];
  /** A detected call has two sides and the all-sound source; a calendar-only Start keeps the owner's last choice. */
  detected: boolean;
  binding: Binding | null;
}

/** What Start shows when the owner presses `Take notes` on an offer. */
export function prefillForOffer(o: Offer): StartPrefill {
  const ev = o.event;
  const sub = ev ? 'From your calendar' : o.name ? `${o.name} call` : o.kind === 'tab' ? 'A call in this tab' : 'A call';
  return {
    heading: ev ? ev.title : 'New meeting',
    sub,
    title: ev ? ev.title : o.kind === 'tab' ? cleanTabTitle(o.tabTitle, o.host) : null,
    people: ev ? ev.people.map(p => ({ displayName: p.name, email: p.email })) : [],
    detected: true,
    binding: o.binding,
  };
}

/** What Start shows when the owner presses Record while the calendar's line is up. */
export function prefillForEvent(e: CalEvent): StartPrefill {
  return {
    heading: e.title, sub: 'From your calendar', title: e.title,
    people: e.people.map(p => ({ displayName: p.name, email: p.email })), detected: false, binding: null,
  };
}

// ── Words (design §2, §3.2) ──────────────────────────────────────────────────

export function offerCaption(o: Offer, firstOffer: boolean): string {
  if (firstOffer) return 'Looks at this Mac only. Not recording yet.';
  return o.event ? 'From your calendar. Not recording yet.' : 'Not recording yet';
}

export function neverLabel(n: NeverEntry): string { return `Never for ${n.label}`; }
export function neverDone(n: NeverEntry): string { return `Okay. Permagent will not offer for ${n.label}.`; }
export const DECLINED_LINE = 'Okay, not this call.';

/** The tab glyph's tooltip. */
export function glyphTooltip(kind: 'call' | 'notes'): string {
  return kind === 'notes' ? 'Notes are being taken on this call' : 'A call is using the microphone';
}

/** Is the live panel where the owner can read it? A floating panel sits under the native
 *  browser, so with a Browser on screen only the docked panel counts. */
export function panelVisibleFor(o: { live: boolean; docked: boolean; browserOnScreen: boolean; documentVisible: boolean }): boolean {
  return o.live && o.documentVisible && (o.docked || !o.browserOnScreen);
}

export function countdownLine(seconds: number): string {
  return `The call tab was closed. Ending the meeting in ${seconds} ${seconds === 1 ? 'second' : 'seconds'}.`;
}
export const CALL_OVER_LINE = 'The call looks over. End the meeting when you are ready.';
