/** Public face of the hold: the pure rule (chatHoldCore.ts, which the store
 *  imports too), the hooks every surface reads, and the clock behind its timers. */
import { useCommandCenter, lastSessionFrameAt, type ChatMessage } from './store';
import { selectDisplayChat, selectHeldIds, type DisplayInput } from './chatHoldCore';
export * from './chatHoldCore';

export function useDisplayChat(): ChatMessage[] {
  return useCommandCenter(selectDisplayChat);
}

export function useHeldChatIds(): ReadonlySet<string> {
  return useCommandCenter(selectHeldIds);
}

// ── The clock: the only timers behind the hold ──────────────────────────────
//
//  - Outage: while a turn runs and its stream is down, keep holding. If it has
//    stayed down for OUTAGE_RELEASE_MS without a break, the turn's trailing text
//    is let out, once, and stays for the rest of the turn.
//  - Attach: a window that has just opened a session waits at most
//    ATTACH_WAIT_MS for the daemon's ActiveRequests frame before it stops
//    treating the chat as possibly mid-turn.
//  Both clear on reconnect, session switch and when the turn ends; `stopChatHoldClock`
//  clears everything (unmount, tests).

export const OUTAGE_RELEASE_MS = 20_000;
export const ATTACH_WAIT_MS = 2_000;
export const SILENT_STREAM_MS = 15_000;
export const BACKSTOP_EVERY_MS = 10_000;

type ClockState = DisplayInput & {
  connectionStatus: string; _reconnectTimer: unknown; _eventSource: unknown; _holdOutageReleased: boolean;
};
type ClockStore = typeof useCommandCenter;

export function startChatHoldClock(store: ClockStore = useCommandCenter): () => void {
  let outage: { timer: ReturnType<typeof setTimeout>; session: string | null } | null = null;
  let releasedSession: string | null = null;
  let attach: { timer: ReturnType<typeof setTimeout>; session: string } | null = null;
  let backstop: ReturnType<typeof setInterval> | null = null;
  let lastCheckAt = 0;
  let lastSession = (store.getState() as unknown as ClockState).chatSessionId ?? null;
  const clearOutage = () => { if (outage) clearTimeout(outage.timer); outage = null; };
  const clearAttach = () => { if (attach) clearTimeout(attach.timer); attach = null; };
  const clearBackstop = () => { if (backstop) clearInterval(backstop); backstop = null; };

  const evaluate = () => {
    const s = store.getState() as unknown as ClockState;
    const session = s.chatSessionId ?? null;
    // A different session: what was known about the old one is not known here.
    if (session !== lastSession) {
      lastSession = session;
      if (s.chatActiveKnown || s._holdAttachPending) store.setState({ chatActiveKnown: false, _holdAttachPending: false });
    }
    // Outage -----------------------------------------------------------------
    const lost = s.isStreaming && s.connectionStatus !== 'connected'
      && !(s.connectionStatus === 'disconnected' && s._reconnectTimer === null); // an intentional disconnect is not an outage
    if (outage && (!lost || outage.session !== session)) clearOutage();
    if (s._holdOutageReleased && (!s.isStreaming || (releasedSession !== null && releasedSession !== session))) {
      releasedSession = null;
      store.setState({ _holdOutageReleased: false });
    }
    if (!s.isStreaming && s._holdShown && Object.keys(s._holdShown).length > 0) store.setState({ _holdShown: {} });
    if (lost && !outage && !s._holdOutageReleased) {
      outage = { session, timer: setTimeout(() => {
        outage = null;
        const now = store.getState() as unknown as ClockState & { chatMessages: { id: string; role: string; content: string }[] };
        if (now.isStreaming && (now.chatSessionId ?? null) === session && now.connectionStatus !== 'connected') {
          // Let out what is written so far, once, and freeze it: text that
          // arrives later is held until the turn really ends.
          const shown = { ...(now._holdShown ?? {}) };
          let lastUser = -1;
          now.chatMessages.forEach((m, i) => { if (m.role === 'user') lastUser = i; });
          now.chatMessages.forEach((m, i) => { if (i > lastUser && m.role === 'assistant') shown[m.id] = Math.max(shown[m.id] ?? 0, m.content.length); });
          releasedSession = session;
          store.setState({ _holdOutageReleased: true, _holdShown: shown });
        }
      }, OUTAGE_RELEASE_MS) };
    }
    // Attach (older daemons only) -------------------------------------------
    const waiting = !!s._holdAttachPending && !!session;
    if (attach && (!waiting || attach.session !== session)) clearAttach();
    if (waiting && !attach) {
      attach = { session: session!, timer: setTimeout(() => {
        attach = null;
        const now = store.getState() as unknown as ClockState;
        if (now.chatSessionId === session) store.setState({ _holdAttachPending: false });
      }, ATTACH_WAIT_MS) };
    }
    // Backstop ---------------------------------------------------------------
    // A held turn must not wait forever on a stream that went silent or was
    // closed on purpose: ask the daemon every 10 s whether the request is gone.
    if (s.isStreaming && session && !backstop) {
      backstop = setInterval(() => {
        const now = store.getState() as unknown as ClockState;
        if (!now.isStreaming) return;
        const closed = now._eventSource === null && now._reconnectTimer === null;
        if (!closed && Date.now() - lastSessionFrameAt() < SILENT_STREAM_MS) return;
        if (Date.now() - lastCheckAt < BACKSTOP_EVERY_MS - 1) return;
        lastCheckAt = Date.now();
        void store.getState().checkTurnStillRunning?.();
      }, BACKSTOP_EVERY_MS / 2);
    } else if (!s.isStreaming && backstop) clearBackstop();
  };
  const unsubscribe = store.subscribe(evaluate);
  evaluate();
  return () => { unsubscribe(); clearOutage(); clearAttach(); clearBackstop(); };
}

let stopClock: (() => void) | null = null;
export function stopChatHoldClock() { stopClock?.(); stopClock = null; }
export function ensureChatHoldClock() { if (!stopClock) stopClock = startChatHoldClock(); }
ensureChatHoldClock();
