/** @vitest-environment jsdom
 *
 * Chat streaming smoothness (2026-08-11 report: "the arrival of new lines can
 * stutter the sidebar chat view as text pours in").
 *
 * Two costs were measured on the pre-fix code, both paid once per streamed
 * delta rather than once per frame:
 *
 *   markdownRendersPerDelta: 5   (in an 8-message conversation — one full
 *                                 react-markdown parse per assistant bubble,
 *                                 growing linearly with history length)
 *   scrollIntoViewPerDelta:  1   with { behavior: 'smooth' } — every call
 *                                 cancels the in-flight smooth animation and
 *                                 restarts it from wherever it had reached
 *
 * These pin both back down. They are cost assertions, not paint assertions:
 * jsdom has no layout, so the scroll container's metrics are supplied here.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act, StrictMode } from 'react';
import { create } from 'zustand';

interface Msg {
  id: string;
  role: 'user' | 'assistant' | 'system';
  content: string;
  timestamp: string;
}

const hoisted = vi.hoisted(() => ({ store: null as unknown as ReturnType<typeof makeStore>, reads: 0 }));

function makeStore() {
  return create<{
    chatMessages: Msg[];
    _streamingMessageId: string | null;
    isStreaming: boolean;
    agentName: string;
    sessionLoadError: string | null;
    chatSessionId: string | null;
    chatHistoryLoaded: boolean;
    chatSendNonce: number;
    _holdShown: Record<string, number>;
    loadSessionMessages: () => void;
  }>(() => ({
    chatMessages: [],
    _streamingMessageId: null,
    isStreaming: true,
    agentName: 'Henry',
    sessionLoadError: null,
    chatSessionId: 's1',
    chatHistoryLoaded: true,
    chatSendNonce: 0,
    // These tests pin scroll and render COST per delta, so the live row is one
    // whose text is already on screen (lib/chatHold.ts `_holdShown`, as after an
    // adopted turn or a long outage): each delta is then visible. The hold
    // itself is tested in MessageList.hold.test.tsx.
    _holdShown: { live: Number.MAX_SAFE_INTEGER, m7: Number.MAX_SAFE_INTEGER, 'row-99': Number.MAX_SAFE_INTEGER },
    loadSessionMessages: () => {},
  }));
}

vi.mock('../../lib/store', () => {
  const s = makeStore();
  hoisted.store = s;
  const useCommandCenter = Object.assign(
    <T,>(select: (state: ReturnType<typeof s.getState>) => T) => s(state => {
      hoisted.reads++;
      return select(state);
    }), s);
  return { useCommandCenter };
});
vi.mock('../settings/useSettings', () => ({ usePersona: () => ({ data: undefined }) }));
vi.mock('../../lib/useVoices', () => ({ useVoicePreview: () => ({ preview: vi.fn(), playingId: null }) }));
vi.mock('../../lib/speakReplies', () => ({
  hasSpokenKey: () => true,
  markReplySpoken: vi.fn(),
  replyDedupeKey: () => 'k',
}));

// react-markdown is the expensive child; count how often it is asked to parse.
const markdownParses: string[] = [];
vi.mock('./DeferredMarkdown', () => ({
  DeferredMarkdown: ({ content }: { content: string }) => {
    markdownParses.push(content);
    return null;
  },
}));

import { MessageList, isAtBottom, isSelfScroll, isLayoutDrivenScroll } from './MessageList';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;
let frames: FrameRequestCallback[];
let scrollIntoViewCalls: unknown[];

/** Metrics + a write log for the scroll container, which jsdom cannot provide. */
let scroller: { el: HTMLElement; scrollTop: number; scrollHeight: number; clientHeight: number; writes: number[] };

function instrumentScroller() {
  const el = container.querySelector('[data-testid="message-scroller"]') as HTMLElement;
  scroller = { el, scrollTop: 0, scrollHeight: 2000, clientHeight: 500, writes: [] };
  Object.defineProperty(el, 'scrollTop', {
    configurable: true,
    get: () => scroller.scrollTop,
    set: (v: number) => { scroller.scrollTop = v; scroller.writes.push(v); },
  });
  Object.defineProperty(el, 'scrollHeight', { configurable: true, get: () => scroller.scrollHeight });
  Object.defineProperty(el, 'clientHeight', { configurable: true, get: () => scroller.clientHeight });
  return scroller;
}

function flushFrames() {
  const queued = frames;
  frames = [];
  queued.forEach(cb => cb(0));
}

beforeEach(() => {
  markdownParses.length = 0;
  scrollIntoViewCalls = [];
  frames = [];
  scroller = undefined as unknown as typeof scroller;
  vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => { frames.push(cb); return frames.length; });
  vi.stubGlobal('cancelAnimationFrame', (id: number) => { delete frames[id - 1]; });
  Element.prototype.scrollIntoView = function (arg?: unknown) { scrollIntoViewCalls.push(arg); };
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  hoisted.store.setState(hoisted.store.getInitialState());
  vi.useRealTimers();
  container.remove();
  vi.unstubAllGlobals();
});

const SETTLED: Msg[] = Array.from({ length: 8 }, (_, i) => ({
  id: `m${i}`,
  role: (i % 2 === 0 ? 'user' : 'assistant') as Msg['role'],
  content: `settled message ${i} with \`code\` in it`,
  timestamp: new Date(2026, 0, 1, 0, i).toISOString(),
}));

async function mountWithStream() {
  hoisted.store.setState({
    isStreaming: true,
    chatMessages: [...SETTLED, { id: 'live', role: 'assistant', content: 'Hel', timestamp: new Date(2026, 0, 1, 1).toISOString() }],
  });
  await act(async () => { root.render(<MessageList />); });
}

/** One streamed delta: the store replaces exactly one message object, and the
 *  transcript gets taller. */
async function streamDelta(text: string, grewBy = 40) {
  if (scroller) scroller.scrollHeight += grewBy;
  await act(async () => {
    hoisted.store.setState(s => ({
      chatMessages: s.chatMessages.map(m => (m.id === 'live' ? { ...m, content: m.content + text } : m)),
    }));
  });
}

describe('streaming does not re-parse the whole transcript', () => {
  it('keeps store subscriptions independent of the number of ordinary messages', async () => {
    await mountWithStream();
    function readsOnUnrelatedChange() {
      hoisted.reads = 0;
      act(() => hoisted.store.setState({}));
      return hoisted.reads;
    }
    const short = readsOnUnrelatedChange();
    expect(short).toBeGreaterThan(0);
    const history = Array.from({ length: 100 }, (_, i) => ({ ...SETTLED[i % SETTLED.length], id: 'row-' + i }));
    act(() => hoisted.store.setState({ chatMessages: history }));
    expect(container.querySelectorAll('[data-message-role]')).toHaveLength(100);
    expect(readsOnUnrelatedChange()).toBe(short);
  });

  it('keeps a finished reply mounted when it becomes history and updates the author name', async () => {
    hoisted.store.setState({ _streamingMessageId: 'live' });
    await mountWithStream();
    const rows = container.querySelectorAll('[data-message-role]');
    const row = rows[rows.length - 1];
    act(() => hoisted.store.setState(s => ({
      _streamingMessageId: null, isStreaming: false, agentName: 'Ada',
      chatMessages: [...s.chatMessages, { id: 'next', role: 'user', content: 'Next', timestamp: '2026-01-02T00:00:00Z' }],
    })));
    expect(row.isConnected).toBe(true);
    expect(row.textContent).toContain('Ada');
  });

  it('on the normal held path a delta draws nothing, parses nothing and writes no scroll position', async () => {
    hoisted.store.setState({ _holdShown: {} });
    await mountWithStream();
    const s = instrumentScroller();
    flushFrames();
    const writes = s.writes.length;
    markdownParses.length = 0;
    await streamDelta('lo');
    await streamDelta(' there');
    flushFrames();
    expect(markdownParses).toEqual([]);
    expect(s.writes.length).toBe(writes);
    expect(container.textContent).not.toContain('Hello there');
  });

  it('a delta re-renders only the message that changed', async () => {
    await mountWithStream();
    const assistantBubbles = SETTLED.filter(m => m.role === 'assistant').length + 1;
    expect(markdownParses).toHaveLength(assistantBubbles); // 5, on mount

    markdownParses.length = 0;
    await act(async () => {
      hoisted.store.setState(s => ({
        chatMessages: s.chatMessages.map(m => (m.id === 'live' ? { ...m, content: m.content + 'lo' } : m)),
      }));
    });

    // Was 5 — one full markdown parse per assistant bubble, per token.
    expect(markdownParses).toEqual(['Hello']);
  });
});

describe('autoscroll pins without animating', () => {
  it('reschedules the initial pin after Strict Mode replays the mount', async () => {
    hoisted.store.setState({ chatMessages: SETTLED, isStreaming: false });
    await act(async () => root.render(<StrictMode><MessageList /></StrictMode>));
    const s = instrumentScroller();
    flushFrames();
    expect(s.writes).toEqual([1500]);
  });

  it('honors a scroll away after the next frame was already requested', async () => {
    await mountWithStream();
    const s = instrumentScroller();
    flushFrames();
    await streamDelta('lo');
    await scrollReaderUp(s);
    flushFrames();
    expect(s.scrollTop).toBe(200);
    expect(s.writes).toEqual([1500]);
  });

  it('follows late formatting after Finish, only while reading the end', async () => {
    const observed = new Map<Element, () => void>();
    vi.stubGlobal('ResizeObserver', class {
      constructor(private notify: () => void) {}
      observe(el: Element) { observed.set(el, this.notify); }
      disconnect() {}
    });
    await mountWithStream();
    const s = instrumentScroller();
    await act(async () => hoisted.store.setState({ isStreaming: false }));
    flushFrames();
    const row = s.el.querySelector('[data-message-role]')!;
    const body = [...observed.keys()].find(el => el !== s.el && el.contains(row));
    expect(body).toBeDefined();
    const resize = observed.get(body!)!;
    s.scrollHeight += 90;
    resize();
    resize();
    flushFrames();
    expect(s.writes).toEqual([1500, 1590]);
    await scrollReaderUp(s);
    s.scrollHeight += 90;
    resize();
    flushFrames();
    expect(s.scrollTop).toBe(200);
  });

  it('never uses smooth scrollIntoView, and writes scrollTop at most once per frame', async () => {
    await mountWithStream();
    const s = instrumentScroller();
    flushFrames();               // the mount pin
    s.writes.length = 0;

    // Four deltas inside a single frame — the burst that used to restart the
    // smooth animation four times.
    await streamDelta('l');
    await streamDelta('o');
    await streamDelta(' t');
    await streamDelta('here');
    expect(s.writes).toHaveLength(0); // nothing written until the frame runs

    flushFrames();
    // One write, and it lands at the bottom as of the LATEST delta — coalescing
    // must not pin to a height that four deltas ago was current.
    expect(s.writes).toEqual([s.scrollHeight - s.clientHeight]);
    expect(scrollIntoViewCalls).toHaveLength(0);
  });

  it('does not disengage on the scroll event its own pin provokes', async () => {
    await mountWithStream();
    const s = instrumentScroller();
    flushFrames();
    act(() => { s.el.dispatchEvent(new Event('scroll')); });

    s.writes.length = 0;
    await streamDelta('lo');
    flushFrames();
    expect(s.writes).toHaveLength(1); // still following
  });

  it('stops pinning once the reader scrolls up, and does not yank them back', async () => {
    await mountWithStream();
    const s = instrumentScroller();
    flushFrames();
    act(() => { s.el.dispatchEvent(new Event('scroll')); });

    // The reader drags up. Not through the setter — this is not our write.
    s.scrollTop = 200;
    act(() => { s.el.dispatchEvent(new Event('scroll')); });

    s.writes.length = 0;
    await streamDelta('lo');
    await streamDelta('ng reply');
    flushFrames();
    expect(s.writes).toHaveLength(0);
    expect(s.scrollTop).toBe(200);
    expect(container.textContent).toContain('Jump to latest');
  });
});

/** The reader has scrolled up mid-reply (pill showing, pin off). */
async function scrollReaderUp(s: typeof scroller) {
  act(() => { s.el.dispatchEvent(new Event('scroll')); });
  s.scrollTop = 200;
  act(() => { s.el.dispatchEvent(new Event('scroll')); });
  expect(container.textContent).toContain('Jump to latest');
}

describe('autoscroll re-engages on the reader\'s own acts', () => {
  it('reader scrolled up, then sends: pins to the bottom and the pill is gone', async () => {
    await mountWithStream();
    const s = instrumentScroller();
    flushFrames();
    await scrollReaderUp(s);

    await act(async () => {
      hoisted.store.setState(st => ({
        chatMessages: [...st.chatMessages, { id: 'u2', role: 'user', content: 'next question', timestamp: new Date(2026, 0, 1, 2).toISOString() }],
        chatSendNonce: st.chatSendNonce + 1,
      }));
    });
    flushFrames();
    expect(s.scrollTop).toBe(s.scrollHeight - s.clientHeight);
    expect(container.textContent).not.toContain('Jump to latest');
  });

  it('reader scrolled up, then this window starts a new turn: pinned again', async () => {
    await mountWithStream();
    const s = instrumentScroller();
    flushFrames();
    await act(async () => { hoisted.store.setState({ isStreaming: false }); });
    await scrollReaderUp(s);

    await act(async () => { hoisted.store.setState({ isStreaming: true, _streamingMessageId: 'live' }); });
    flushFrames();
    expect(s.scrollTop).toBe(s.scrollHeight - s.clientHeight);
    expect(container.textContent).not.toContain('Jump to latest');
  });

  it('a scroll event caused by a container resize does not disengage', async () => {
    await mountWithStream();
    const s = instrumentScroller();
    flushFrames();
    act(() => { s.el.dispatchEvent(new Event('scroll')); });

    // The composer grows: the scroller gets shorter and the browser shifts scrollTop.
    s.clientHeight = 380;
    s.scrollTop = 1500;
    act(() => { s.el.dispatchEvent(new Event('scroll')); });
    expect(container.textContent).not.toContain('Jump to latest');

    s.writes.length = 0;
    await streamDelta('lo');
    flushFrames();
    expect(s.writes.length).toBeGreaterThan(0); // still following the stream
    expect(s.scrollTop).toBe(s.scrollHeight - s.clientHeight);
  });

  it('reply_after_user_send_is_visible_without_jump_20261019', async () => {
    // Incident: one browser-generated scroll event (layout) switched the pin off,
    // and the next send + long reply stayed below the fold until "Jump to latest".
    await mountWithStream();
    const s = instrumentScroller();
    flushFrames();
    s.clientHeight = 420; // layout change, then a stray scroll event
    s.scrollTop = 1000;
    act(() => { s.el.dispatchEvent(new Event('scroll')); });
    await scrollReaderUp(s); // and the reader browses up for a while

    await act(async () => {
      hoisted.store.setState(st => ({
        isStreaming: false,
        chatMessages: [...st.chatMessages, { id: 'u3', role: 'user', content: 'again', timestamp: new Date(2026, 0, 1, 3).toISOString() }],
        chatSendNonce: st.chatSendNonce + 1,
      }));
    });
    await act(async () => { hoisted.store.setState({ isStreaming: true }); });
    for (let i = 0; i < 5; i++) await streamDelta(' more text', 300);
    flushFrames();
    expect(s.scrollTop).toBe(s.scrollHeight - s.clientHeight);
    expect(container.textContent).not.toContain('Jump to latest');
  });
});

describe('layout-driven scroll rule', () => {
  it('a shrinking scrollHeight while engaged does not disengage (fails without the rule)', async () => {
    await mountWithStream();
    const s = instrumentScroller();
    flushFrames();
    act(() => { s.el.dispatchEvent(new Event('scroll')); });
    // Indicator unmounts: content shrinks 300px, browser leaves us 100px short.
    s.scrollHeight = 1700;
    s.scrollTop = 1100;
    act(() => { s.el.dispatchEvent(new Event('scroll')); });
    expect(container.textContent).not.toContain('Jump to latest');
  });

  it('a resize followed by a genuine reader scroll-up DOES disengage', async () => {
    const observers: Array<() => void> = [];
    vi.stubGlobal('ResizeObserver', class { constructor(cb: () => void) { observers.push(cb); } observe() {} disconnect() {} });
    await mountWithStream();
    const s = instrumentScroller();
    flushFrames();
    act(() => { s.el.dispatchEvent(new Event('scroll')); });
    s.clientHeight = 380; // composer grows while the reader is idle
    observers.forEach(cb => cb());
    s.scrollTop = 200; // then the reader's first scroll-up
    act(() => { s.el.dispatchEvent(new Event('scroll')); });
    expect(container.textContent).toContain('Jump to latest');
  });

  it('isLayoutDrivenScroll: far from the bottom is the reader, not layout', () => {
    const pinned = { scrollHeight: 2000, clientHeight: 500 };
    expect(isLayoutDrivenScroll(pinned, { scrollHeight: 2000, scrollTop: 1500, clientHeight: 380 })).toBe(true);
    expect(isLayoutDrivenScroll(pinned, { scrollHeight: 2000, scrollTop: 200, clientHeight: 380 })).toBe(false);
    expect(isLayoutDrivenScroll(pinned, { scrollHeight: 2400, scrollTop: 200, clientHeight: 500 })).toBe(false);
  });
});

describe('autoscroll engages on mount with history', () => {
  it('pins to the bottom on mount without any scroll event', async () => {
    await mountWithStream();
    const s = instrumentScroller();
    flushFrames();
    expect(s.scrollTop).toBe(s.scrollHeight - s.clientHeight);
    expect(container.textContent).not.toContain('Jump to latest');
  });
});

describe('scroll-position predicates', () => {
  it('treats a reader within the slack of the end as following the stream', () => {
    expect(isAtBottom({ scrollHeight: 2000, scrollTop: 1500, clientHeight: 500 })).toBe(true);
    expect(isAtBottom({ scrollHeight: 2000, scrollTop: 1450, clientHeight: 500 })).toBe(true);
    expect(isAtBottom({ scrollHeight: 2000, scrollTop: 1400, clientHeight: 500 })).toBe(false);
  });

  it('recognises the position it just wrote, and nothing else', () => {
    expect(isSelfScroll(1500, 1500)).toBe(true);
    expect(isSelfScroll(1500, 1499)).toBe(true);  // sub-pixel clamping
    expect(isSelfScroll(1400, 1500)).toBe(false);
    expect(isSelfScroll(1500, null)).toBe(false); // no write outstanding
  });
});
