/** @vitest-environment jsdom
 *
 * What the transcript draws while a turn runs, and at the moment it ends.
 * Real store, real hold rule; only the markdown parser and voice are stubbed.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react';

vi.mock('../settings/useSettings', () => ({ usePersona: () => ({ data: undefined }) }));
vi.mock('../../lib/useVoices', () => ({ useVoicePreview: () => ({ preview: vi.fn(), playingId: null }) }));
vi.mock('./DeferredMarkdown', () => ({ DeferredMarkdown: ({ content }: { content: string }) => <span>{content}</span> }));

import { useCommandCenter as store, type ChatMessage } from '../../lib/store';
import { MessageList, answerRevealTop, plainText } from './MessageList';
import { space } from '../../styles/tokens';
import { api } from '../../lib/api';
import { syncOpenSessionOnce } from '../../lib/liveSessionSync';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;
const at = (n: number) => new Date(2026, 0, 1, 0, n).toISOString();
const NOTE = "The scanner isn't running, so I'm starting it now";
const ANSWER = 'It is running now, and the first scan is queued.';
const toolTurn = (over: Partial<ChatMessage> = {}): ChatMessage[] => [
  { id: 'u', role: 'user', content: 'go ahead', timestamp: at(1) },
  { id: 'live', role: 'assistant', content: `${NOTE}\n\n${ANSWER}`, timestamp: at(2), liveAnswerStart: NOTE.length + 2,
    tool_calls: [{ id: 't1', name: 'shell', arguments: {}, live: true, result: 'ok' }] as ChatMessage['tool_calls'], ...over },
];

async function mount(rows: ChatMessage[], streaming = true) {
  store.setState({
    chatMessages: rows, isStreaming: streaming, _streamingMessageId: streaming ? 'live' : null,
    chatSessionId: 's1', chatHistoryLoaded: true, connectionStatus: 'connected', sessionLoadError: null,
  });
  await act(async () => { root.render(<MessageList />); });
}
const text = () => container.textContent ?? '';
// Occurrences in drawn bubbles (the screen-reader announcer is counted apart).
const count = (needle: string) => [...container.querySelectorAll('[data-message-role]')]
  .map(n => n.textContent ?? '').join('\n').split(needle).length - 1;

beforeEach(() => {
  vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => setTimeout(() => cb(0), 0));
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe('while the turn runs', () => {
  it('draws no assistant text at all: only the working indicator and the quiet steps strip', async () => {
    await mount(toolTurn());
    expect(text()).not.toContain("isn't running");
    expect(text()).not.toContain('running now');
    expect(container.querySelector('[data-testid="assistant-work-group-toggle"]')?.textContent).toBe('1 step so far');
    expect([...container.querySelectorAll('[role="status"]')].map(n => n.textContent).join(' ')).toMatch(/Replying|Waiting/);
  });

  it('an answer with no tools draws nothing but the indicator', async () => {
    await mount([toolTurn()[0], { id: 'live', role: 'assistant', content: 'Partial words', thinking: 'hmm', timestamp: at(2) }]);
    expect(text()).not.toContain('Partial');
    expect(text()).not.toContain('hmm');
    expect(container.querySelector('[data-message-role="assistant"]')).toBeNull();
  });

  it('the expanded strip shows the note before the tool call, never the text after it', async () => {
    await mount(toolTurn());
    await act(async () => { (container.querySelector('[data-testid="assistant-work-group-toggle"]') as HTMLElement).click(); });
    const details = container.querySelector('[data-testid="assistant-work-group-details"]')!;
    expect(details.textContent).toContain(NOTE);
    expect(text()).not.toContain('first scan');
  });

  it('a note before the tool call is not drawn outside the strip either', async () => {
    await mount(toolTurn());
    expect(container.querySelectorAll('[data-message-role="assistant"]')).toHaveLength(0);
  });

  it('shows an approval request at once, with the note that explains it above the card', async () => {
    const rows = toolTurn();
    rows[1] = { ...rows[1], liveNoteStart: 0, tool_calls: [{ id: 't1', name: 'shell', arguments: {}, live: true, awaitingApproval: true, approvalPrompt: 'Run it?' }] as ChatMessage['tool_calls'] };
    await mount(rows);
    expect(container.querySelector('[data-message-role="assistant"]')).not.toBeNull();
    expect(text()).not.toContain('first scan');
    const bubble = container.querySelector('[data-message-role="assistant"]')!.textContent ?? '';
    expect(bubble).toContain(NOTE);
    expect(container.querySelector('[data-testid="assistant-work-group"]')).toBeNull();
  });

  it('shows a notice at once', async () => {
    const rows = toolTurn({ notice: { kind: 'creditsExhausted', text: 'Out of credit' } as ChatMessage['notice'], tool_calls: undefined, liveAnswerStart: undefined, content: 'partial' });
    await mount(rows);
    expect(text()).toContain('Out of credit');
    expect(text()).not.toContain('partial');
  });

  it('reload in the middle of a turn: a stored row with no tool call yet stays hidden', async () => {
    await mount([toolTurn()[0], { id: 's1', role: 'assistant', content: 'I have started on it', timestamp: at(2) }]);
    expect(text()).not.toContain('I have started');
  });

  it('earlier turns are untouched', async () => {
    await mount([
      { id: 'u0', role: 'user', content: 'earlier', timestamp: at(0) },
      { id: 'a0', role: 'assistant', content: 'earlier answer', timestamp: at(0) },
      ...toolTurn(),
    ]);
    expect(text()).toContain('earlier answer');
  });
});

describe('approval cards and the strip', () => {
  const approvalRow = (awaiting: boolean) => toolTurn({
    liveNoteStart: 0,
    tool_calls: [{ id: 't1', name: 'shell', arguments: {}, live: true, awaitingApproval: awaiting, ...(awaiting ? {} : { result: 'ok' }) }] as ChatMessage['tool_calls'],
  });

  it('an answered approval keeps its note and card on screen, not in the strip, until the turn ends', async () => {
    await mount(approvalRow(false));
    expect(container.querySelector('[data-testid="assistant-work-group"]')).toBeNull();
    expect(text()).toContain(NOTE);
    expect(text()).not.toContain('first scan');
  });

  it('the strip carries no transcript anchor, so the answer is the only node with its id', async () => {
    await mount(toolTurn());
    await act(async () => { (container.querySelector('[data-testid="assistant-work-group-toggle"]') as HTMLElement).click(); });
    await act(async () => { store.setState({ isStreaming: false, _streamingMessageId: null }); });
    expect(container.querySelectorAll('[data-message-id="live"]')).toHaveLength(1);
  });

  it('an approval card leaving the hold is not an answer: no entrance, nothing announced', async () => {
    const rows = approvalRow(true);
    rows[1] = { ...rows[1], content: NOTE, liveAnswerStart: NOTE.length + 2 };
    await mount(rows);
    await act(async () => { store.setState({ isStreaming: false, _streamingMessageId: null }); });
    expect(container.querySelector('[data-testid="reply-announcer"]')!.textContent).toBe('');
    expect(container.querySelector('.pa-row-in')).toBeNull();
  });

  it('reads the answer to a screen reader as plain words, not markdown', async () => {
    await mount(toolTurn({ content: `${NOTE}\n\n**Done** - see [the docs](http://x.test)`, }));
    await act(async () => { store.setState({ isStreaming: false, _streamingMessageId: null }); });
    expect(container.querySelector('[data-testid="reply-announcer"]')!.textContent).toBe('Done - see the docs');
  });
});

describe('when the turn ends', () => {
  it('the whole answer appears once, as one bubble with the row entrance, and the live copy is not duplicated', async () => {
    await mount(toolTurn());
    await act(async () => { store.setState({ isStreaming: false, _streamingMessageId: null }); });
    expect(count(ANSWER)).toBe(1);
    const bubble = [...container.querySelectorAll('[data-message-role="assistant"]')].find(n => n.textContent?.includes(ANSWER))!;
    expect(bubble.closest('.pa-row-in')).not.toBeNull();
    expect(bubble.textContent).not.toContain(NOTE); // the note stays in the strip
  });

  it('the same row survives the Finish rehydrate: same node, still once', async () => {
    await mount(toolTurn());
    await act(async () => { store.setState({ isStreaming: false, _streamingMessageId: null }); });
    const before = container.querySelector(`[data-message-id="live"]`)!;
    await act(async () => {
      store.setState({ chatMessages: [
        toolTurn()[0],
        { id: 'step', role: 'assistant', content: NOTE, timestamp: at(2), tool_calls: [{ id: 't1', name: 'shell', arguments: {}, result: 'ok' }] as ChatMessage['tool_calls'] },
        { id: 'live', role: 'assistant', content: ANSWER, timestamp: at(3) },
      ] });
    });
    expect(container.querySelector(`[data-message-id="live"]`)).toBe(before);
    expect(count(ANSWER)).toBe(1);
  });

  it('when the turn ends, the text written after the last tool call shows', async () => {
    await mount(toolTurn());
    await act(async () => { store.setState({ isStreaming: false, _streamingMessageId: null }); });
    expect(text()).toContain('first scan is queued');
  });

  it('tells a screen reader once, in one piece, and says nothing while the turn runs', async () => {
    await mount(toolTurn());
    const announcer = () => container.querySelector('[data-testid="reply-announcer"]')!;
    expect(announcer().textContent).toBe('');
    await act(async () => { store.setState({ isStreaming: false, _streamingMessageId: null }); });
    expect(announcer().textContent).toBe(ANSWER);
    expect(announcer().getAttribute('aria-live')).toBe('polite');
  });
});

describe('scrolling when the answer arrives', () => {
  /** jsdom has no layout: give the scroller and the answer row real numbers. */
  function layout(answerHeight: number) {
    const el = container.querySelector('[data-testid="message-scroller"]') as HTMLElement;
    const sc = { top: 1200, writes: [] as number[] };
    Object.defineProperty(el, 'scrollTop', { configurable: true, get: () => sc.top, set: (v: number) => { sc.top = v; sc.writes.push(v); } });
    Object.defineProperty(el, 'scrollHeight', { configurable: true, get: () => 3000 });
    Object.defineProperty(el, 'clientHeight', { configurable: true, get: () => 500 });
    el.getBoundingClientRect = () => ({ top: 100, height: 500 } as DOMRect);
    const proto = HTMLElement.prototype.getBoundingClientRect;
    HTMLElement.prototype.getBoundingClientRect = function () {
      return this.getAttribute('data-message-id') === 'live' ? ({ top: 800, height: answerHeight } as DOMRect) : proto.call(this);
    };
    return { el, sc, restore: () => { HTMLElement.prototype.getBoundingClientRect = proto; } };
  }
  // Animation frames run only when the test says so: no timer, no load dependence.
  let frames = new Map<number, FrameRequestCallback>();
  let frameId = 0;
  beforeEach(() => {
    frames = new Map();
    vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => { frames.set(++frameId, cb); return frameId; });
    vi.stubGlobal('cancelAnimationFrame', (id: number) => { frames.delete(id); });
  });
  const flushFrames = () => act(async () => {
    while (frames.size) { const [id, cb] = [...frames][0]; frames.delete(id); cb(0); }
  });
  const finishTurn = () => act(async () => { store.setState({ isStreaming: false, _streamingMessageId: null }); });
  const rehydrate = () => act(async () => { store.setState({ chatHistoryLoaded: false }); });
  const rehydrated = () => act(async () => { store.setState({ chatHistoryLoaded: true }); });

  it('an answer taller than the visible area is shown from its beginning and stays there through the rehydrate', async () => {
    await mount(toolTurn());
    const { sc, restore } = layout(1400);
    try {
      await finishTurn();
      expect(sc.writes[sc.writes.length - 1]).toBe(1200 + (800 - 100) - space.sm);
      const placed = sc.top;
      await rehydrate(); await rehydrated();
      await flushFrames();
      expect(sc.top).toBe(placed);
    } finally { restore(); }
  });

  it('a turn adopted from the poll (started elsewhere) does not pull a reader who scrolled up', async () => {
    await mount([toolTurn()[0]], false);
    const { el, sc, restore } = layout(200);
    try {
      await flushFrames();
      sc.top = 100;
      await act(async () => { el.dispatchEvent(new Event('scroll')); });
      sc.writes.length = 0;
      // The ordinary 10 s poll finds the other device's turn running.
      vi.spyOn(api, 'getSession').mockResolvedValue({ id: 's1', updated_at: new Date().toISOString(), active_request_ids: ['req-elsewhere'],
        conversation: [{ id: 'su', role: 'user', created: 1, content: [{ type: 'text', text: 'go ahead' }] }] } as never);
      vi.spyOn(api, 'getSessionActivity').mockResolvedValue({ active_request_ids: ['req-elsewhere'] });
      await act(async () => { await syncOpenSessionOnce(); });
      expect(store.getState().isStreaming).toBe(true);
      await flushFrames();
      expect(sc.writes).toEqual([]);
      expect(sc.top).toBe(100);
    } finally { restore(); }
  });

  it('a short answer is left to the ordinary pin to the bottom', async () => {
    await mount(toolTurn());
    const { sc, restore } = layout(120);
    try {
      await finishTurn();
      await flushFrames();
      expect(sc.writes[sc.writes.length - 1]).toBe(3000 - 500);
    } finally { restore(); }
  });

  it('a reader who scrolled up is not moved', async () => {
    await mount(toolTurn());
    const { el, sc, restore } = layout(1400);
    try {
      await flushFrames();
      await act(async () => { sc.top = 100; el.dispatchEvent(new Event('scroll')); }); // the reader's own scroll, far from the end
      sc.writes.length = 0;
      await finishTurn();
      // ...and the reload that follows Finish does not pull them down either.
      await rehydrate(); await rehydrated();
      await flushFrames();
      expect(sc.writes).toEqual([]);
      expect(sc.top).toBe(100);
    } finally { restore(); }
  });
});

describe('the reveal reads the live scroll position', () => {
  // A browser delivers the reader's scroll event a frame after they moved, and
  // pulls scrollTop itself when the scroll range shrinks. Neither may be confused
  // with the other when the answer lands before our next pin.
  const pill = () => container.textContent?.includes('Jump to latest') ?? false;
  async function scene(opts: { answerHeight: number; after: { scrollHeight: number; clientHeight: number; scrollTop: number } }) {
    const frames = new Map<number, FrameRequestCallback>();
    let id = 0;
    vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => { frames.set(++id, cb); return id; });
    vi.stubGlobal('cancelAnimationFrame', (n: number) => { frames.delete(n); });
    await mount(toolTurn());
    const el = container.querySelector('[data-testid="message-scroller"]') as HTMLElement;
    const box = { top: 1200, scrollHeight: 3000, clientHeight: 500, writes: [] as number[] };
    Object.defineProperty(el, 'scrollTop', { configurable: true, get: () => box.top, set: (v: number) => { box.top = v; box.writes.push(v); } });
    Object.defineProperty(el, 'scrollHeight', { configurable: true, get: () => box.scrollHeight });
    Object.defineProperty(el, 'clientHeight', { configurable: true, get: () => box.clientHeight });
    el.getBoundingClientRect = () => ({ top: 100, height: box.clientHeight } as DOMRect);
    const proto = HTMLElement.prototype.getBoundingClientRect;
    // The answer starts 700 below the scroller's top, or just inside the box once it has shrunk.
    let answerTop = 800;
    HTMLElement.prototype.getBoundingClientRect = function () {
      return this.getAttribute('data-message-id') === 'live' ? ({ top: answerTop, height: opts.answerHeight } as DOMRect) : proto.call(this);
    };
    const flush = () => act(async () => { while (frames.size) { const [k, cb] = [...frames][0]; frames.delete(k); cb(0); } });
    await flush(); // our own pin
    expect(box.top).toBe(3000 - 500);
    box.writes.length = 0;
    return {
      el, box, flush, restore: () => { HTMLElement.prototype.getBoundingClientRect = proto; },
      change: (top: number) => { Object.assign(box, opts.after, { top: opts.after.scrollTop }); answerTop = top; },
      finish: () => act(async () => { store.setState({ isStreaming: false, _streamingMessageId: null }); }),
    };
  }

  it('a reader who moved up, scroll event not yet delivered, is not moved by the reveal', async () => {
    const t = await scene({ answerHeight: 1400, after: { scrollHeight: 3000, clientHeight: 500, scrollTop: 100 } });
    try {
      t.change(800); // the answer is far below the visible area
      await t.finish();
      expect(t.box.writes).toEqual([]);
      expect(t.box.top).toBe(100);
      expect(container.textContent).toContain('first scan is queued');
      await act(async () => { t.el.dispatchEvent(new Event('scroll')); }); // the late event agrees
      expect(t.box.writes).toEqual([]);
    } finally { t.restore(); }
  });

  it('content that got 200px shorter pulls scrollTop down: a short answer is still pinned into view, no pill', async () => {
    const t = await scene({ answerHeight: 120, after: { scrollHeight: 2920, clientHeight: 500, scrollTop: 2300 } }); // 200px shorter, plus the 120px answer
    try {
      t.change(100 + 500 + 8); // starts at the bottom edge plus the gap between rows: just below the fold
      await t.finish();
      await t.flush();
      expect(pill()).toBe(false);
      expect(t.box.top).toBe(2920 - 500); // pinned to the new bottom
    } finally { t.restore(); }
  });

  it('a scroller 100px taller pulls scrollTop down: a tall answer is still shown from its beginning', async () => {
    const t = await scene({ answerHeight: 1400, after: { scrollHeight: 4400, clientHeight: 600, scrollTop: 2400 } }); // taller box, plus the 1400px answer
    try {
      t.change(100 + 600 + 8); // just below the fold of the taller box
      await t.finish();
      expect(t.box.writes.length).toBeGreaterThan(0); // the reveal ran
      expect(t.box.top).toBe(2400 + (100 + 600 + 8 - 100) - space.sm);
    } finally { t.restore(); }
  });
});

describe('plainText', () => {
  it('drops emphasis marks but keeps underscores and asterisks inside words', () => {
    expect(plainText('**bold** and _soft_ and snake_case_name and 2*3')).toBe('bold and soft and snake_case_name and 2*3');
  });
});

describe('answerRevealTop', () => {
  const box = { scrollTop: 900, clientHeight: 500, scrollerTop: 100 };
  it('puts the start of a tall answer at the top of the visible area', () => {
    expect(answerRevealTop({ ...box, answerTop: 700, answerHeight: 1400 })).toBe(900 + 600 - space.sm);
  });
  it('leaves a short answer to the ordinary pin', () => {
    expect(answerRevealTop({ ...box, answerTop: 700, answerHeight: 300 })).toBeNull();
  });
  it('never scrolls above the top', () => {
    expect(answerRevealTop({ scrollTop: 0, clientHeight: 500, scrollerTop: 100, answerTop: 100, answerHeight: 900 })).toBe(0);
  });
});

describe('Stop', () => {
  class Stream {
    onmessage!: (event: { data: string; lastEventId: string }) => void;
    onopen!: () => void;
    onerror!: () => void;
    close = vi.fn();
    emit(frame: unknown) { this.onmessage({ data: JSON.stringify(frame), lastEventId: '' }); }
  }
  const TAIL = 'The scanner is runn';
  const dm = (id: string, role: string, content: object[], created: number) => ({ id, role, created, content });
  const STEP = dm('step', 'assistant', [{ type: 'text', text: NOTE },
    { type: 'toolRequest', id: 't1', toolCall: { status: 'success', value: { name: 'shell', arguments: {} } } }], 2);
  const announcer = () => container.querySelector('[data-testid="reply-announcer"]')?.textContent ?? '';
  const bubbles = () => [...container.querySelectorAll('[data-message-role="assistant"]')].map(n => n.textContent ?? '');

  /** Wait for a condition, not a duration: yields to pending promises and timers until it holds. */
  const until = async (cond: () => boolean) => {
    for (let i = 0; i < 2000 && !cond(); i++) await act(async () => { await new Promise(r => setTimeout(r, 0)); });
    expect(cond()).toBe(true);
  };
  /** Own turn, stopped by the owner; the hub stored `stored` and the read that follows Finish answers on `release`. */
  async function stopped(phase: 'answer' | 'tool', sid: string) {
    const { api } = await import('../../lib/api');
    vi.stubGlobal('EventSource', Stream);
    vi.spyOn(api, 'sessionEventsUrl').mockResolvedValue('http://test/');
    const live: ChatMessage = phase === 'answer'
      ? { id: 'live', role: 'assistant', content: `${NOTE}\n\n${TAIL}`, thinking: 'deciding what to say', timestamp: at(2), liveNoteStart: 0, liveAnswerStart: NOTE.length + 2,
          tool_calls: [{ id: 't1', name: 'shell', arguments: {}, result: 'ok', success: true, live: true }] as ChatMessage['tool_calls'] }
      : { id: 'live', role: 'assistant', content: NOTE, timestamp: at(2), liveNoteStart: 0, liveAnswerStart: NOTE.length + 2,
          tool_calls: [{ id: 't1', name: 'shell', arguments: {}, live: true }] as ChatMessage['tool_calls'] };
    store.setState({
      chatSessionId: sid, _lastEventSessionId: sid, chatActiveKnown: true, _holdAttachPending: false, isStreaming: true, _streamingMessageId: 'live',
      _activeRequestId: 'req-stop-' + sid, chatHistoryLoaded: true, sessionLoadError: null, connectionStatus: 'connected', _explicitStopAttempt: null, _holdShown: {},
      chatMessages: [{ id: 'u', role: 'user', content: 'start the scanner', timestamp: at(1) }, live],
      loadSkills: vi.fn(), loadProposals: vi.fn(),
    });
    const stored = phase === 'answer' ? [dm('su', 'user', [{ type: 'text', text: 'start the scanner' }], 1), STEP]
      : [dm('su', 'user', [{ type: 'text', text: 'start the scanner' }], 1)];
    let release!: () => void;
    let readStarted = false;
    vi.spyOn(api, 'getSession').mockImplementation(() => new Promise(resolve => {
      readStarted = true;
      release = () => resolve({ id: sid, updated_at: new Date().toISOString(), conversation: stored, active_request_ids: [] } as never);
    }));
    vi.spyOn(api, 'getSessionActivity').mockResolvedValue({ active_request_ids: ['req-stop-' + sid] });
    vi.spyOn(api, 'cancelReply').mockResolvedValue({ cancelled: true } as never);
    await act(async () => { root.render(<MessageList />); });
    await act(async () => { await store.getState().connectSession(sid); });
    const es = store.getState()._eventSource as unknown as Stream;
    await act(async () => { es.onopen?.(); });
    await act(async () => { await store.getState().stopStreaming(); });
    await act(async () => { es.emit({ type: 'Finish', reason: 'stop', token_state: {}, request_id: 'req-stop-' + sid }); });
    await until(() => readStarted); // the read that follows Finish is in flight
    return { release: async () => {
      await act(async () => { release(); });
      await until(() => store.getState().chatHistoryLoaded); // ...and has been applied
    } };
  }

  it('the words the hub never stored are not released: no fragment, nothing announced, before or after the read', async () => {
    const { release } = await stopped('answer', 'stop-answer');
    expect(container.textContent).not.toContain(TAIL);
    expect(container.textContent).not.toContain('deciding what to say');
    expect(announcer()).toBe('');
    await release();
    expect(container.textContent).not.toContain(TAIL);
    expect(bubbles().join('|')).toContain(NOTE); // the stored first step
    expect(announcer()).toBe('');
  });

  it('a Stop during a tool call: nothing is invented, nothing is announced', async () => {
    const { release } = await stopped('tool', 'stop-tool');
    expect(store.getState().isStreaming).toBe(false);
    expect(announcer()).toBe('');
    await release();
    expect(bubbles().join('|')).not.toContain(TAIL);
    expect(announcer()).toBe('');
  });
});
