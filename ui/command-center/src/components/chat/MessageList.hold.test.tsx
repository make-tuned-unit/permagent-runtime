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

  it('Stop shows the text written so far after the last tool call', async () => {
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
      await act(async () => { await new Promise(r => setTimeout(r, 20)); });
      expect(sc.top).toBe(placed);
    } finally { restore(); }
  });

  it('a turn adopted from the poll (started elsewhere) does not pull a reader who scrolled up', async () => {
    await mount([toolTurn()[0]], false);
    const { el, sc, restore } = layout(200);
    try {
      await act(async () => { await new Promise(r => setTimeout(r, 20)); });
      sc.top = 100;
      await act(async () => { el.dispatchEvent(new Event('scroll')); });
      sc.writes.length = 0;
      await act(async () => { store.setState({ isStreaming: true, _streamingMessageId: null, _activeRequestId: 'req-elsewhere' }); });
      await act(async () => { await new Promise(r => setTimeout(r, 20)); });
      expect(sc.writes).toEqual([]);
      expect(sc.top).toBe(100);
    } finally { restore(); }
  });

  it('a short answer is left to the ordinary pin to the bottom', async () => {
    await mount(toolTurn());
    const { sc, restore } = layout(120);
    try {
      await finishTurn();
      await act(async () => { await new Promise(r => setTimeout(r, 20)); });
      expect(sc.writes[sc.writes.length - 1]).toBe(3000 - 500);
    } finally { restore(); }
  });

  it('a reader who scrolled up is not moved', async () => {
    await mount(toolTurn());
    const { el, sc, restore } = layout(1400);
    try {
      await act(async () => { await new Promise(r => setTimeout(r, 20)); });
      sc.top = 100; // the reader's own scroll, far from the end
      await act(async () => { el.dispatchEvent(new Event('scroll')); });
      sc.writes.length = 0;
      await finishTurn();
      // ...and the reload that follows Finish does not pull them down either.
      await rehydrate(); await rehydrated();
      await act(async () => { await new Promise(r => setTimeout(r, 20)); });
      expect(sc.writes).toEqual([]);
      expect(sc.top).toBe(100);
    } finally { restore(); }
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
