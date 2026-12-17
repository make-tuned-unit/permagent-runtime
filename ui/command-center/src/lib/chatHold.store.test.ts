/** @vitest-environment jsdom
 *
 * The hold, end to end through the real store: frames in, what a surface may
 * draw out. Owner report: "he streamed a couple words then they disappeared as
 * he was making tool calls. I don't want any streamed writing until he is
 * fully ready to respond to me."
 */
import { afterEach, expect, it, vi } from 'vitest';
import { api } from './api';
import { stopEventPruning } from './eventBus';
import { useCommandCenter as store, type ChatMessage } from './store';
import { selectDisplayChat } from './chatHold';

class Stream {
  onmessage!: (event: { data: string; lastEventId: string }) => void;
  onerror!: () => void;
  onopen!: () => void;
  close = vi.fn();
  emit(frame: unknown, id?: number) {
    this.onmessage({ data: JSON.stringify(frame), lastEventId: id === undefined ? '' : String(id) });
  }
}
const frame = (block: object, role = 'assistant') => ({ type: 'Message', message: { role, created: 0, content: [block] } });
const text = (t: string) => frame({ type: 'text', text: t });
const thinking = (t: string) => frame({ type: 'thinking', thinking: t });
const toolRequest = (id: string) => frame({ type: 'toolRequest', id, toolCall: { status: 'success', value: { name: 'shell', arguments: {} } } });
const toolResponse = (id: string) => frame({
  type: 'toolResponse', id, toolResult: { status: 'success', value: { content: [{ type: 'text', text: 'ok' }] } },
}, 'user');
const finish = (request_id?: string, reason = 'stop') => ({ type: 'Finish', reason, token_state: {}, ...(request_id ? { request_id } : {}) });

const view = () => selectDisplayChat(store.getState());
/** Prose a surface would draw for the assistant (bubbles and the strip's notes). */
const drawn = () => view().filter(m => m.role === 'assistant').flatMap(m => [m.content, m.thinking ?? '']).filter(Boolean);
const notes = () => view().map(m => m.holdNote).filter(Boolean);

async function connect(opts: { own?: boolean } = {}) {
  vi.stubGlobal('EventSource', Stream);
  vi.spyOn(api, 'sessionEventsUrl').mockResolvedValue('http://test/');
  const own = opts.own !== false;
  store.setState({
    chatSessionId: 'session', isStreaming: true, _streamingMessageId: own ? 'live' : null,
    _activeRequestId: 'req-1', _lastEventId: null, events: [], liveTokens: null, connectionStatus: 'connected',
    _thinkingBreakPending: false, _textBreakPending: false, _pendingContext: null,
    chatMessages: own ? [
      { id: 'u', role: 'user', content: 'start it', timestamp: '2026-01-01T00:00:00.000Z' },
      { id: 'live', role: 'assistant', content: '', timestamp: '2026-01-01T00:00:01.000Z' },
    ] : [],
    loadSessionMessages: vi.fn(), loadSkills: vi.fn(), loadProposals: vi.fn(),
  });
  await store.getState().connectSession('session');
  const stream = store.getState()._eventSource as unknown as Stream;
  stream.onopen?.();
  store.setState({ connectionStatus: 'connected' });
  return stream;
}

afterEach(() => {
  store.getState().disconnectSession();
  stopEventPruning();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it('note, then tool call, then answer: nothing is drawn until the turn ends', async () => {
  const s = await connect();
  s.emit(thinking('let me look'));
  s.emit(text("The scanner isn't running, "));
  s.emit(text("so I'm starting it now"));
  expect(drawn()).toEqual([]);
  s.emit(toolRequest('t1'));
  expect(drawn()).toEqual([]);
  expect(notes()).toEqual(["The scanner isn't running, so I'm starting it now"]);
  s.emit(toolResponse('t1'));
  s.emit(text('It is '));
  s.emit(text('running now.'));
  expect(drawn()).toEqual([]);
  expect(JSON.stringify(view())).not.toContain('running now');
  // The store itself kept everything.
  expect(store.getState().chatMessages[1].content).toContain('running now.');
  expect(store.getState().chatMessages[1].thinking).toBe('let me look');

  s.emit(finish('req-1'));
  expect(store.getState().isStreaming).toBe(false);
  const rows = view();
  expect(rows).toBe(store.getState().chatMessages);
  expect(rows[1].content).toContain('running now.');
});

it('an answer with no tools: nothing until Finish, then the whole answer at once', async () => {
  const s = await connect();
  s.emit(text('Hel'));
  s.emit(text('lo there'));
  expect(view().map(m => m.id)).toEqual(['u']);
  s.emit(finish('req-1'));
  expect(view()[1].content).toBe('Hello there');
});

it('a notice in the middle of a turn shows at once', async () => {
  const s = await connect();
  s.emit(text('partial'));
  s.emit(frame({ type: 'systemNotification', notificationType: 'creditsExhausted', msg: 'Out of credit' }));
  const row = view().find(m => m.id === 'live')!;
  expect(row.notice).toMatchObject({ text: 'Out of credit' });
  expect(row.content).toBe('');
  expect(drawn()).toEqual([]);
});

it('an approval in the middle of a turn shows at once, without the prose', async () => {
  const s = await connect();
  s.emit(text('I will remove the folder'));
  s.emit(frame({ type: 'toolConfirmationRequest', id: 't9', prompt: 'Remove it?' }));
  s.emit(toolRequest('t9'));
  s.emit(frame({ type: 'toolConfirmationRequest', id: 't9', prompt: 'Remove it?' }));
  const row = view().find(m => m.id === 'live')!;
  expect(row.tool_calls?.[0]).toMatchObject({ id: 't9', awaitingApproval: true });
  expect(row.content).toBe('');
});

it('a Finish replayed from an EARLIER request does not release the running turn', async () => {
  const s = await connect({ own: false });
  // Window attached mid-turn: ActiveRequests names the running request, then the
  // buffered history replays, including the previous turn's Finish.
  s.emit({ type: 'ActiveRequests', request_ids: ['req-live'] });
  store.setState({ chatMessages: [
    { id: 'u', role: 'user', content: 'q', timestamp: '2026-01-01T00:00:00.000Z' },
    { id: 'stored', role: 'assistant', content: 'written so far', timestamp: '2026-01-01T00:00:01.000Z' },
  ] });
  s.emit(finish('req-old'));
  expect(store.getState().isStreaming).toBe(true);
  expect(drawn()).toEqual([]);
  s.emit({ type: 'Error', error: 'old failure', request_id: 'req-old' });
  expect(store.getState().isStreaming).toBe(true);
  s.emit(finish('req-live'));
  expect(store.getState().isStreaming).toBe(false);
  expect(drawn()).toEqual(['written so far']);
});

it('reload in the middle of a turn: stored rows of the running turn are held', async () => {
  const s = await connect({ own: false });
  s.emit({ type: 'ActiveRequests', request_ids: ['req-live'] });
  store.setState({ chatMessages: [
    { id: 'old-u', role: 'user', content: 'earlier', timestamp: '2026-01-01T00:00:00.000Z' },
    { id: 'old-a', role: 'assistant', content: 'earlier answer', timestamp: '2026-01-01T00:00:01.000Z' },
    { id: 'u', role: 'user', content: 'now', timestamp: '2026-01-01T00:01:00.000Z' },
    { id: 's1', role: 'assistant', content: 'Checking first', timestamp: '2026-01-01T00:01:01.000Z',
      tool_calls: [{ id: 't1', name: 'shell', arguments: {}, result: 'ok' }] as ChatMessage['tool_calls'] },
    { id: 's2', role: 'assistant', content: 'Here is what I found', timestamp: '2026-01-01T00:01:02.000Z' },
  ] });
  expect(drawn()).toEqual(['earlier answer']);
  expect(notes()).toEqual(['Checking first']);
});

it('Stop (and a lost connection) shows the text written so far, in one piece', async () => {
  const s = await connect();
  s.emit(text('half an answer'));
  expect(drawn()).toEqual([]);
  store.setState({ connectionStatus: 'disconnected' });
  expect(drawn()).toEqual(['half an answer']);
  store.setState({ connectionStatus: 'connected' });
  expect(drawn()).toEqual([]);
  vi.spyOn(api, 'cancelReply').mockResolvedValue({ cancelled: false });
  await store.getState().stopStreaming();
  expect(store.getState().isStreaming).toBe(false);
  expect(drawn()).toEqual(['half an answer']);
});

it('an Error ends the hold and shows the text so far beside the error', async () => {
  const s = await connect();
  s.emit(text('before the failure'));
  s.emit({ type: 'Error', error: 'provider down', request_id: 'req-1' });
  expect(store.getState().isStreaming).toBe(false);
  expect(drawn()).toEqual(['before the failure']);
  expect(view()[view().length - 1].content).toContain('provider down');
});
