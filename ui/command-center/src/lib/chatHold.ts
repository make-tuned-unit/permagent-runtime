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

/** Project the running turn. `active` is "a turn is running and its stream is
 *  alive"; when false the input is returned untouched. Pure. */
export function holdLiveTurn(messages: ChatMessage[], active: boolean): HeldChat {
  if (!active) return { messages, held: NONE };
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
    if (i < start || m.role !== 'assistant') { out.push(m); continue; }
    const hasCalls = (m.tool_calls?.length ?? 0) > 0;
    const visible = ownerMustSee(m);
    let note = '';
    let withheld = false;
    if (hasCalls && i <= lastTool) {
      // Text up to the tool request is the note that introduced it. In a live
      // aggregate everything after `liveAnswerStart` was written after the
      // latest request and stays withheld.
      const noteEnd = i === lastTool && m.liveAnswerStart !== undefined
        ? Math.max(0, m.liveAnswerStart - 2) : m.content.length;
      note = m.content.slice(0, noteEnd);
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
    if (hasCalls) pendingNote = '';
    if (!keeps) {
      // Text-only prose has nothing the owner may see: the row is not drawn.
      changed = true;
      continue;
    }
    if (!m.content && !m.thinking && !m.context_attached && !m.holdNote && !holdNote.trim()) {
      out.push(m);
      continue;
    }
    changed = true;
    const row: ChatMessage = { ...m, content: '', thinking: undefined, context_attached: undefined };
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

interface DisplayInput {
  chatMessages: ChatMessage[];
  isStreaming: boolean;
  connectionStatus: string;
}

let cache: { input: ChatMessage[]; active: boolean; result: HeldChat } | null = null;

function project(s: DisplayInput): HeldChat {
  // A dropped stream ends the hold: the text so far is shown, as for Stop.
  const active = s.isStreaming && s.connectionStatus !== 'disconnected' && s.connectionStatus !== 'error';
  if (cache && cache.input === s.chatMessages && cache.active === active) return cache.result;
  const next = holdLiveTurn(s.chatMessages, active);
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
  cache = { input: s.chatMessages, active, result };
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
