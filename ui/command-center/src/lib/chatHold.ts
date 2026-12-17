/**
 * The one rule for what a chat surface may show while a turn is running.
 *
 * The client cannot know that streamed text is the final answer until the turn
 * finishes: a model that writes "The scanner isn't running, so I'm starting it
 * now" and then calls a tool has just written a note, not an answer. Showing
 * it live and tucking it into the steps strip a moment later made words appear
 * and vanish. So while a turn runs, no prose and no reasoning is shown at all.
 *
 * Every surface that draws chat messages reads them through `useDisplayChat`
 * (or `selectDisplayChat`), which projects the store's rows. The store keeps
 * everything; only what is displayed changes.
 *
 *  - Text and reasoning of the running turn are withheld.
 *  - A note written BEFORE the latest tool call is kept in `holdNote`, which
 *    only the expanded "N steps" strip reads. Text after the latest tool call
 *    may be the answer, so it never leaves the store until the turn ends.
 *  - Things the owner must act on or know about pass through at once: approval
 *    requests, images, notices and errors.
 *  - When the turn ends (Finish, Stop, Error, or a lost connection) the
 *    projection is the identity, so everything appears in one piece.
 */
import { useCommandCenter, type ChatMessage } from './store';

/** Rows the owner must see even mid-turn: an approval waiting on them, an
 *  image, or something the daemon said about itself ("out of credit"). The
 *  steps strip must never swallow these. */
export function ownerMustSee(msg: ChatMessage): boolean {
  if (msg.role !== 'assistant') return false;
  if ((msg.tool_calls ?? []).some(tc => tc.awaitingApproval === true)) return true;
  return (msg.images?.length ?? 0) > 0 || !!msg.notice;
}

const NONE: ReadonlySet<string> = new Set();

function joinNotes(a: string, b: string): string {
  if (!a.trim()) return b.trim() ? b : '';
  if (!b.trim()) return a;
  return `${a}\n\n${b}`;
}

export interface HeldChat {
  /** What every surface draws. The input array itself when nothing is held. */
  messages: ChatMessage[];
  /** Ids of rows that currently carry withheld prose. */
  held: ReadonlySet<string>;
}

/** `turn`: a turn is running; hold everything after the last user message.
 *  `trailing`: not yet known whether one is running (just attached); hold only
 *  what follows the latest tool call, so a finished chat barely changes.
 *  `off`: show everything. */
export type HoldMode = 'off' | 'turn' | 'trailing';

/** Project the running turn. `true` means `turn`, `false` means `off` (the
 *  input is returned untouched). Pure. */
export function holdLiveTurn(messages: ChatMessage[], mode: boolean | HoldMode): HeldChat {
  const hold: HoldMode = mode === true ? 'turn' : mode === false ? 'off' : mode;
  if (hold === 'off') return { messages, held: NONE };
  let lastUser = -1;
  for (let i = messages.length - 1; i >= 0; i--) {
    if (messages[i].role === 'user') { lastUser = i; break; }
  }
  const start = lastUser + 1;
  let lastTool = -1;
  for (let i = messages.length - 1; i >= start; i--) {
    if (messages[i].role === 'assistant' && (messages[i].tool_calls?.length ?? 0) > 0) { lastTool = i; break; }
  }

  const out: ChatMessage[] = [];
  const held = new Set<string>();
  let changed = false;
  let pendingNote = '';
  for (let i = 0; i < messages.length; i++) {
    const m = messages[i];
    if (i < start || m.role !== 'assistant' || (hold === 'trailing' && i <= lastTool)) { out.push(m); continue; }
    const hasCalls = (m.tool_calls?.length ?? 0) > 0;
    const visible = ownerMustSee(m);
    let note = '';
    let lastNote = '';
    let withheld = false;
    if (hasCalls && i <= lastTool) {
      // Text up to the tool request is the note that introduced it. In a live
      // aggregate everything after `liveAnswerStart` was written after the
      // latest request and stays withheld.
      const noteEnd = i === lastTool && m.liveAnswerStart !== undefined
        ? Math.max(0, m.liveAnswerStart - 2) : m.content.length;
      note = m.content.slice(0, noteEnd);
      // The note that introduced the LATEST request is the text since the
      // request before it; earlier notes belong to earlier calls.
      lastNote = i === lastTool && m.liveNoteStart !== undefined ? m.content.slice(m.liveNoteStart, noteEnd) : note;
      withheld = !!m.content.slice(noteEnd).trim() || !!m.thinking?.trim();
    } else if (i < lastTool) {
      // A text-only row before a later tool call is that call's note too.
      pendingNote = joinNotes(pendingNote, m.content);
      withheld = !!m.thinking?.trim();
    } else {
      withheld = !!m.content.trim() || !!m.thinking?.trim();
    }
    if (withheld) held.add(m.id);

    const keeps = hasCalls || (m.images?.length ?? 0) > 0 || !!m.notice;
    const holdNote = hasCalls && !visible ? joinNotes(pendingNote, note) : '';
    // A call parked for the owner's approval: the note written just before it
    // is the reason for the request, so it shows with the card.
    const approvalNote = hasCalls && (m.tool_calls ?? []).some(tc => tc.awaitingApproval === true)
      ? joinNotes(pendingNote, lastNote) : '';
    if (hasCalls) pendingNote = '';
    if (!keeps) {
      // Text-only prose has nothing the owner may see: the row is not drawn.
      changed = true;
      continue;
    }
    if (approvalNote.trim() && approvalNote === m.content && !m.thinking && !m.context_attached && !m.holdNote) {
      out.push(m);
      continue;
    }
    if (!approvalNote.trim() && !m.content && !m.thinking && !m.context_attached && !m.holdNote && !holdNote.trim()) {
      out.push(m);
      continue;
    }
    changed = true;
    const row: ChatMessage = { ...m, content: approvalNote.trim() ? approvalNote : '', thinking: undefined, context_attached: undefined };
    if (holdNote.trim()) row.holdNote = holdNote; else delete row.holdNote;
    out.push(row);
  }
  return changed ? { messages: out, held } : { messages, held: NONE };
}

// A text delta replaces one immutable store row. Reuse the previous projected
// objects when nothing visible changed, so a withheld delta re-renders nothing.
function shallowSame(a: ChatMessage, b: ChatMessage): boolean {
  const ak = Object.keys(a) as (keyof ChatMessage)[];
  const bk = Object.keys(b) as (keyof ChatMessage)[];
  if (ak.length !== bk.length) return false;
  return ak.every(k => a[k] === b[k]);
}

function sameHeld(a: ReadonlySet<string>, b: ReadonlySet<string>): boolean {
  if (a.size !== b.size) return false;
  for (const id of a) if (!b.has(id)) return false;
  return true;
}

export interface DisplayInput {
  chatMessages: ChatMessage[];
  isStreaming: boolean;
  chatSessionId?: string | null;
  chatActiveKnown?: boolean;
  chatSessionUpdatedAt?: number | null;
  _holdOutageReleased?: boolean;
  _holdAttachExpired?: boolean;
}

/** A chat that changed this recently might still be mid-turn. */
export const FRESH_CHAT_MS = 15_000;

function holdMode(s: DisplayInput): HoldMode {
  // A running turn is held until it ends, unless its stream stayed down so long
  // that the text so far was let out (chatHoldClock below); after that it stays.
  if (s.isStreaming) return s._holdOutageReleased ? 'off' : 'turn';
  // Just attached: whether a turn is running is not known until the daemon's
  // first ActiveRequests frame. Only a chat that changed moments ago can be
  // mid-turn, so an old finished chat is never touched (no flicker).
  if (s.chatSessionId && !s.chatActiveKnown && !s._holdAttachExpired
    && typeof s.chatSessionUpdatedAt === 'number' && Date.now() - s.chatSessionUpdatedAt <= FRESH_CHAT_MS) return 'trailing';
  return 'off';
}

let cache: { input: ChatMessage[]; mode: HoldMode; result: HeldChat } | null = null;

function project(s: DisplayInput): HeldChat {
  const mode = holdMode(s);
  if (cache && cache.input === s.chatMessages && cache.mode === mode) return cache.result;
  const next = holdLiveTurn(s.chatMessages, mode);
  let result = next;
  const prev = cache?.result;
  if (prev && next.messages !== s.chatMessages && prev.messages !== cache?.input) {
    const rows = next.messages.map((m, i) => (prev.messages[i] && shallowSame(prev.messages[i], m) ? prev.messages[i] : m));
    const sameRows = rows.length === prev.messages.length && rows.every((m, i) => m === prev.messages[i]);
    result = {
      messages: sameRows ? prev.messages : rows,
      held: sameHeld(prev.held, next.held) ? prev.held : next.held,
    };
  }
  cache = { input: s.chatMessages, mode, result };
  return result;
}

/** The rows a surface may draw right now. A stable reference while nothing
 *  visible changes. */
export function selectDisplayChat(s: DisplayInput): ChatMessage[] {
  return project(s).messages;
}

/** Ids of rows whose prose is withheld right now. */
export function selectHeldIds(s: DisplayInput): ReadonlySet<string> {
  return project(s).held;
}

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

type ClockState = DisplayInput & { connectionStatus: string; _reconnectTimer: unknown };
type ClockStore = typeof useCommandCenter;

export function startChatHoldClock(store: ClockStore = useCommandCenter): () => void {
  let outage: { timer: ReturnType<typeof setTimeout>; session: string | null } | null = null;
  let releasedSession: string | null = null;
  let attach: { timer: ReturnType<typeof setTimeout>; session: string } | null = null;
  const clearOutage = () => { if (outage) clearTimeout(outage.timer); outage = null; };
  const clearAttach = () => { if (attach) clearTimeout(attach.timer); attach = null; };

  const evaluate = () => {
    const s = store.getState() as unknown as ClockState;
    // Outage ---------------------------------------------------------------
    const lost = s.isStreaming && s.connectionStatus !== 'connected'
      && !(s.connectionStatus === 'disconnected' && s._reconnectTimer === null); // an intentional disconnect is not an outage
    if (outage && (!lost || outage.session !== (s.chatSessionId ?? null))) clearOutage();
    if (s._holdOutageReleased && (!s.isStreaming || (releasedSession !== null && releasedSession !== (s.chatSessionId ?? null)))) { releasedSession = null; store.setState({ _holdOutageReleased: false }); }
    if (lost && !outage && !s._holdOutageReleased) {
      const session = s.chatSessionId ?? null;
      outage = { session, timer: setTimeout(() => {
        outage = null;
        const now = store.getState() as unknown as ClockState;
        if (now.isStreaming && (now.chatSessionId ?? null) === session && now.connectionStatus !== 'connected') {
          releasedSession = session;
          store.setState({ _holdOutageReleased: true });
        }
      }, OUTAGE_RELEASE_MS) };
    }
    // Attach ---------------------------------------------------------------
    const waiting = !!s.chatSessionId && !s.chatActiveKnown && !s._holdAttachExpired;
    if (attach && (!waiting || attach.session !== s.chatSessionId)) clearAttach();
    if (waiting && !attach) {
      const session = s.chatSessionId!;
      attach = { session, timer: setTimeout(() => {
        attach = null;
        const now = store.getState() as unknown as ClockState;
        if (now.chatSessionId === session && !now.chatActiveKnown) store.setState({ _holdAttachExpired: true });
      }, ATTACH_WAIT_MS) };
    }
  };
  const unsubscribe = store.subscribe(evaluate);
  evaluate();
  return () => { unsubscribe(); clearOutage(); clearAttach(); };
}

let stopClock: (() => void) | null = null;
export function stopChatHoldClock() { stopClock?.(); stopClock = null; }
export function ensureChatHoldClock() { if (!stopClock) stopClock = startChatHoldClock(); }
ensureChatHoldClock();
