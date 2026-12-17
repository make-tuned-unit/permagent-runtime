// Cross-window voice conversation signaling.
//
// ARCHITECTURE (2026-07-29, replaces the handoff design): the voice ENGINE —
// mic, VAD, playback, socket — lives in the MAIN window permanently and never
// migrates. The main window always exists, so the conversation physically
// cannot be interrupted by opening/closing the chat window. Every other
// surface (the popped-out chat window's orb) is a MIRROR: it renders from the
// live feed below and sends commands back.
//
// Transport is localStorage polling, NOT `storage` events — WKWebView does
// not reliably deliver storage events across separate webviews (the original
// handoff design died on exactly that), and a 150-400ms poll of a single key
// is free.

const LIVE_KEY = 'permagent-voice-live';
const END_KEY = 'permagent-voice-end';
const START_KEY = 'permagent-voice-start';
const INTERRUPT_KEY = 'permagent-voice-interrupt';
const CMD_FRESH_MS = 10_000;
/** The owner heartbeats every ~150ms; 2s staleness = owner gone. */
const LIVE_FRESH_MS = 2_000;

/** Active tap states, plus a hands-free session even while its mic reports error. */
export function voiceFeedIsActive(sessionId: string | null, state: string, handsFree = false): boolean {
  return !!sessionId && (handsFree || (state !== 'idle' && state !== 'error'));
}

// ── Live feed (owner → mirrors) ─────────────────────────────────────────────

export interface LiveConversation {
  state: string;
  /** Smoothed 0..~1 audio level so mirror orbs dance with the real audio. */
  level: number;
  /** Existing chat mirrors see only hands-free; the float can mirror tap too. */
  mode?: 'handsfree' | 'tap';
}

export function publishLiveConversation(state: string, level: number, mode: 'handsfree' | 'tap' = 'handsfree'): void {
  try {
    localStorage.setItem(LIVE_KEY, JSON.stringify({ state, level, mode, at: Date.now() }));
  } catch { /* private mode */ }
}

export function clearLiveConversation(): void {
  try { localStorage.removeItem(LIVE_KEY); } catch { /* ignore */ }
}

export function readLiveConversation(surface?: 'handsfree' | 'float'): LiveConversation | null {
  try {
    const raw = localStorage.getItem(LIVE_KEY);
    if (!raw) return null;
    const t = JSON.parse(raw) as { state?: string; level?: number; mode?: 'handsfree' | 'tap'; at?: number };
    if (typeof t.at !== 'number' || Date.now() - t.at > LIVE_FRESH_MS) return null;
    if (typeof t.state !== 'string') return null;
    // Legacy records were published only by hands-free sessions.
    const mode = t.mode === 'tap' ? 'tap' : 'handsfree';
    const view = surface ?? (typeof window !== 'undefined'
      && new URLSearchParams(window.location.search).get('view') === 'float' ? 'float' : 'handsfree');
    if (view === 'handsfree' && mode !== 'handsfree') return null;
    return {
      state: t.state,
      level: typeof t.level === 'number' ? t.level : 0,
      mode,
    };
  } catch {
    return null;
  }
}

// ── Commands (mirrors → owner, polled by the owner) ─────────────────────────

function requestCmd(key: string): void {
  try { localStorage.setItem(key, String(Date.now())); } catch { /* ignore */ }
}

function consumeCmd(key: string): boolean {
  try {
    const raw = localStorage.getItem(key);
    if (!raw) return false;
    localStorage.removeItem(key);
    const at = Number(raw);
    return Number.isFinite(at) && Date.now() - at <= CMD_FRESH_MS;
  } catch {
    return false;
  }
}

/** Mirror-orb click: ask the owner to end the conversation. */
export function requestVoiceEnd(): void { requestCmd(END_KEY); }
export function consumeVoiceEnd(): boolean { return consumeCmd(END_KEY); }

/** End requests apply to any active voice session, including push-to-talk. */
export function shouldHonorVoiceEnd(sessionId: string | null, state: string, handsFree = false): boolean {
  return voiceFeedIsActive(sessionId, state, handsFree);
}

/** Consume and apply an End request for whichever active voice mode owns mic. */
export function handleVoiceEndCommand(
  sessionId: string | null,
  state: string,
  handsFree: boolean,
  actions: { setHandsFree: (on: boolean) => void; deactivate: () => void; cancelPendingStart?: () => void; startPending?: () => boolean },
): boolean {
  if (!consumeVoiceEnd()) return false;
  const active = shouldHonorVoiceEnd(sessionId, state, handsFree);
  const starting = actions.startPending?.() ?? false;
  if (!active && !starting) return false;
  actions.cancelPendingStart?.();
  actions.setHandsFree(false);
  actions.deactivate();
  return true;
}

/** Chat-window mic button: ask the owner to start a hands-free conversation. */
export function requestVoiceStart(): void { requestCmd(START_KEY); }
export function consumeVoiceStart(): boolean { return consumeCmd(START_KEY); }

/** Barge-in from a mirror surface: stop Henry mid-reply without ending the
 *  conversation. Without this, spacebar in the popped-out window swallowed the
 *  keystroke and did nothing while the tooltip promised an interrupt. */
export function requestVoiceInterrupt(): void { requestCmd(INTERRUPT_KEY); }
export function consumeVoiceInterrupt(): boolean { return consumeCmd(INTERRUPT_KEY); }

// ── Floating Henry widget → owner ───────────────────────────────────────────
// The floating widget is a mirror like the popped-out chat orb: it reads the
// live feed above and sends commands back. No engine, no second socket.
const FLOAT_CHAT_KEY = 'permagent-float-chat';
const FLOAT_CLOSE_KEY = 'permagent-float-close';
const FLOAT_READY_KEY = 'permagent-float-ready';

/** Bring Permagent forward to the conversation (chat dock). */
export function requestFloatChat(): void { requestCmd(FLOAT_CHAT_KEY); }
export function consumeFloatChat(): boolean { return consumeCmd(FLOAT_CHAT_KEY); }
/** The widget's own close button: ask the main window to hide Henry (the widget has no permission to hide itself). */
export function requestFloatClose(): void { requestCmd(FLOAT_CLOSE_KEY); }
export function consumeFloatClose(): boolean { return consumeCmd(FLOAT_CLOSE_KEY); }
/** Child widget announces a usable body surface for the matching open attempt. */
export function requestFloatReady(token: string): void {
  try { localStorage.setItem(FLOAT_READY_KEY, JSON.stringify({ token, at: Date.now() })); } catch { /* private mode */ }
}
/** Consume only a fresh readiness acknowledgement for this native open attempt. */
export function consumeFloatReady(token: string): boolean {
  try {
    const raw = localStorage.getItem(FLOAT_READY_KEY);
    if (!raw) return false;
    const ready = JSON.parse(raw) as { token?: string; at?: number };
    if (ready.token !== token || typeof ready.at !== 'number' || Date.now() - ready.at > CMD_FRESH_MS) return false;
    localStorage.removeItem(FLOAT_READY_KEY);
    return true;
  } catch { return false; }
}

/** Consume a fresh readiness announcement from ANY open attempt (a widget that reloaded asks to be revealed again). */
export function consumeAnyFloatReady(): string | null {
  try {
    const raw = localStorage.getItem(FLOAT_READY_KEY);
    if (!raw) return null;
    const ready = JSON.parse(raw) as { token?: string; at?: number };
    localStorage.removeItem(FLOAT_READY_KEY);
    if (typeof ready.token !== 'string' || typeof ready.at !== 'number' || Date.now() - ready.at > CMD_FRESH_MS) return null;
    return ready.token;
  } catch { return null; }
}

/** Read any active microphone fault relayed by VoiceHost (`permagent-voice-verdict`)
 *  without importing the full voice engine into the lightweight float bundle. */
export function readFloatVoiceError(): string | null {
  try {
    const raw = localStorage.getItem('permagent-voice-verdict');
    if (!raw) return null;
    const parsed = JSON.parse(raw) as { error?: unknown };
    return typeof parsed.error === 'string' && parsed.error ? parsed.error : null;
  } catch {
    return null;
  }
}
