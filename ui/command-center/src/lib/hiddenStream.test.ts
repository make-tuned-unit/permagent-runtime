/** @vitest-environment jsdom */
import { afterEach, expect, it, vi } from 'vitest';
import { api } from './api';
import { stopEventPruning } from './eventBus';
import { useCommandCenter as store } from './store';

class Stream {
  onmessage!: (event: { data: string; lastEventId: string }) => void;
  onerror!: () => void;
  close = vi.fn();
  emit(frame: unknown, id: number) {
    this.onmessage({ data: JSON.stringify(frame), lastEventId: String(id) });
  }
}

const message = (block: object, role = 'assistant') => ({
  type: 'Message', message: { role, created: 0, content: [block] },
});
const textFrame = (text: string) => message({ type: 'text', text });
const source = () => store.getState()._eventSource as unknown as Stream;
const messageNow = () => store.getState().chatMessages[0];
let visibility: DocumentVisibilityState;

async function connect(hidden: boolean) {
  visibility = hidden ? 'hidden' : 'visible';
  vi.spyOn(document, 'visibilityState', 'get').mockImplementation(() => visibility);
  vi.stubGlobal('EventSource', Stream);
  vi.spyOn(api, 'sessionEventsUrl').mockResolvedValue('http://test/');
  store.setState({
    chatSessionId: 'session', isStreaming: true, _streamingMessageId: 'answer',
    _activeRequestId: 'request', _lastEventId: null, events: [], liveTokens: null,
    _thinkingBreakPending: false, _textBreakPending: false, _pendingContext: null,
    chatMessages: [{ id: 'answer', role: 'assistant', content: '', timestamp: 'now' }],
    loadSessionMessages: vi.fn(), loadSkills: vi.fn(), loadProposals: vi.fn(),
  });
  await store.getState().connectSession('session');
  return source();
}

afterEach(() => {
  store.getState().disconnectSession();
  stopEventPruning();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

async function replay(hidden: boolean, focus = false, reconnect = false) {
  let stream = await connect(hidden);
  let changes = 0;
  const unsubscribe = store.subscribe((state, old) => {
    if (state.chatMessages !== old.chatMessages) changes++;
  });
  const latencies: number[] = [];
  let cursor = 0;
  try {
    for (let i = 0; i < 1000; i++) {
      if (i % 50 === 0) stream.emit(message({ type: 'thinking', thinking: 'idea' + i }), ++cursor);
      const frame = { ...textFrame(i + ' '), token_state: { outputTokens: i } };
      const start = performance.now();
      stream.emit(frame, ++cursor);
      if (!hidden) {
        const answer = messageNow().content;
        latencies.push(performance.now() - start);
        expect(answer.endsWith(i + ' ')).toBe(true);
      }
      if (i === 213 || i === 768) {
        const id = String(i);
        stream.emit(message({ type: 'toolRequest', id, toolCall: { name: 'read' } }), ++cursor);
        expect(messageNow().liveAnswerStart).toBe(messageNow().content.length + 2);
        stream.emit(message({ type: 'toolResponse', id, toolResult: 'ok' }, 'user'), ++cursor);
      }
      if (reconnect && i === 407) {
        stream.onerror();
        stream.emit(textFrame('closed'), 9998);
        expect(store.getState()._lastEventId).toBe(String(cursor));
        expect(messageNow().content.endsWith('407 ')).toBe(true);
        await store.getState().connectSession('session');
        expect(api.sessionEventsUrl).toHaveBeenLastCalledWith('session', String(cursor));
        stream.emit(textFrame('stale'), 9999);
        stream = source();
      }
      if (focus && i === 499) {
        visibility = 'visible';
        document.dispatchEvent(new Event('visibilitychange'));
        expect(messageNow().content.endsWith('499 ')).toBe(true);
      }
    }
    stream.emit({ type: 'Finish', reason: 'stop' }, ++cursor);
    expect(store.getState().isStreaming).toBe(false);
    expect(store.getState()._lastEventId).toBe(String(cursor));
    expect(messageNow().content.endsWith('999 ')).toBe(true);
    expect(messageNow().tool_calls?.map(c => c.id)).toEqual(['213', '768']);
    const p95 = latencies.sort((a, b) => a - b)[949];
    return { message: messageNow(), changes, p95 };
  } finally {
    unsubscribe();
    store.getState().disconnectSession();
  }
}

it('preserves text, reasoning, tools and cursor while cutting hidden chat notifications by at least 75%', async () => {
  const foreground = await replay(false);
  const hidden = await replay(true);
  console.info('Foreground p95 ms to store, foreground and hidden updates', foreground.p95, foreground.changes, hidden.changes);
  expect(hidden.message).toEqual(foreground.message);
  expect((await replay(true, false, true)).message).toEqual(foreground.message);
  expect((await replay(true, true, true)).message).toEqual(foreground.message);
  expect(hidden.changes).toBeLessThanOrEqual(foreground.changes / 4);
});

it('keeps cursor and usage live while hidden, flushing on timer, focus and error', async () => {
  vi.useFakeTimers();
  const stream = await connect(true);
  stream.emit({ ...textFrame('a'), token_state: { outputTokens: 12 } }, 1);
  expect(store.getState()._lastEventId).toBe('1');
  expect(store.getState().liveTokens?.outputTokens).toBe(12);
  expect(store.getState().events[0]?.event_type).toBe('Message');
  expect(messageNow().content).toBe('');
  vi.advanceTimersByTime(80);
  expect(messageNow().content).toBe('a');
  stream.emit(textFrame('b'), 2);
  window.dispatchEvent(new Event('focus'));
  expect(messageNow().content).toBe('ab');
  stream.emit(textFrame('c'), 3);
  stream.emit({ type: 'Error', error: 'interrupted' }, 4);
  expect(messageNow().content).toBe('abc');
  expect(store.getState().chatMessages[1].content).toContain('interrupted');
});

it('flushes before local stop recovery and ignores an obsolete session even with a reused placeholder id', async () => {
  vi.useFakeTimers();
  const stream = await connect(true);
  stream.emit(textFrame('a🌐'), 1);
  vi.spyOn(api, 'cancelReply').mockResolvedValue({ cancelled: false });
  await store.getState().stopStreaming();
  expect(messageNow()).toMatchObject({ content: 'a🌐', paceInitialVisibleChars: 2 });
  const second = await connect(true);
  second.emit(textFrame('late'), 2);
  store.setState({ chatSessionId: 'other' });
  vi.advanceTimersByTime(100);
  expect(messageNow().content).toBe('');
});
