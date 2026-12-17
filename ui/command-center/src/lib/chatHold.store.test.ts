/** @vitest-environment jsdom
 *
 * The hold, end to end through the real store: frames in, what a surface may
 * draw out. Owner report: "he streamed a couple words then they disappeared as
 * he was making tool calls. I don't want any streamed writing until he is
 * fully ready to respond to me."
 */
import { afterEach, describe, expect, it, vi } from 'vitest';
import { api } from './api';
import { stopEventPruning } from './eventBus';
import { useCommandCenter as store, type ChatMessage } from './store';
import { selectDisplayChat, stopChatHoldClock, ensureChatHoldClock } from './chatHold';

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

const realLoad = store.getState().loadSessionMessages;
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
    _activeRequestId: 'req-1', _lastEventId: null, events: [], liveTokens: null, connectionStatus: 'connected', chatActiveKnown: true, _holdOutageReleased: false, _holdAttachPending: false, _holdShown: {}, chatSessionUpdatedAt: null,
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
  store.setState({ connectionStatus: 'connected', chatActiveKnown: true });
  return stream;
}

afterEach(() => {
  store.getState().disconnectSession();
  stopEventPruning();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
  store.setState({ _holdOutageReleased: false, _holdAttachPending: false, _holdShown: {}, chatSessionUpdatedAt: null, _reconnectTimer: null, chatHistoryLoaded: true });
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

it('an approval shows at once with its reason; text after it is held, and card and note stay once answered', async () => {
  const s = await connect();
  s.emit(text('I will remove the folder'));
  s.emit(frame({ type: 'toolConfirmationRequest', id: 't9', prompt: 'Remove it?' }));
  s.emit(toolRequest('t9'));
  s.emit(frame({ type: 'toolConfirmationRequest', id: 't9', prompt: 'Remove it?' }));
  const row = view().find(m => m.id === 'live')!;
  expect(row.tool_calls?.[0]).toMatchObject({ id: 't9', awaitingApproval: true });
  expect(row.content).toBe('I will remove the folder');
  s.emit(text('while you decide'));
  expect(JSON.stringify(view())).not.toContain('while you decide');
  s.emit(toolResponse('t9'));
  const after = view().find(m => m.id === 'live')!;
  // Answered or not, the card and its note stay on screen until the turn ends.
  expect(after.content).toBe('I will remove the folder');
  expect(after.holdNote).toBeUndefined();
  expect(after.holdVisible).toBe(true);
});

it('a note before an ordinary tool call never shows on screen', async () => {
  const s = await connect();
  s.emit(text('checking the scanner'));
  s.emit(toolRequest('t1'));
  const row = view().find(m => m.id === 'live')!;
  expect(row.content).toBe('');
  expect(row.holdNote).toBe('checking the scanner');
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
  // An adopted turn ends once the read that follows has answered (here a stub).
  expect(store.getState().isStreaming).toBe(true);
  await new Promise(r => setTimeout(r, 0));
  expect(store.getState().isStreaming).toBe(false);
  expect(drawn()).toEqual(['written so far']);
});

it('reload in the middle of a turn: stored rows of the running turn are held', async () => {
  const s = await connect({ own: false });
  s.emit({ type: 'ActiveRequests', request_ids: ['req-reload'] });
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

const current = () => store.getState()._eventSource as unknown as Stream;

it('a 3 second blip shows nothing, and a later reconnect does not start a release', async () => {
  vi.useFakeTimers();
  const s = await connect();
  s.emit(text('half an answer'));
  s.onerror();
  await vi.advanceTimersByTimeAsync(3000);
  expect(drawn()).toEqual([]);
  current().onopen();
  await vi.advanceTimersByTimeAsync(30_000);
  expect(drawn()).toEqual([]);
  expect(store.getState()._holdOutageReleased).toBe(false);
});

it('a 20 second outage shows the text once, and it stays after the connection returns', async () => {
  vi.useFakeTimers();
  const s = await connect();
  s.emit(text('half an answer'));
  s.onerror();
  // Reconnect attempts flap the status through "connecting"; that is still an outage.
  await vi.advanceTimersByTimeAsync(19_000);
  expect(drawn()).toEqual([]);
  await vi.advanceTimersByTimeAsync(1_500);
  expect(drawn()).toEqual(['half an answer']);
  current().onopen();
  store.setState({ connectionStatus: 'connected' });
  await vi.advanceTimersByTimeAsync(30_000);
  expect(drawn()).toEqual(['half an answer']); // never hidden again
  // What was let out is frozen: text that arrives afterwards is held to the end.
  current().emit(text(' and then some more'));
  expect(drawn()).toEqual(['half an answer']);
  // The turn really ending clears the latch for the next turn.
  current().emit(finish('req-1'));
  expect(store.getState()._holdOutageReleased).toBe(false);
  store.setState({ isStreaming: true });
  expect(drawn()).toEqual([]);
});

it('switching session or tearing the clock down mid-outage cancels the release', async () => {
  vi.useFakeTimers();
  const s = await connect();
  s.emit(text('half an answer'));
  s.onerror();
  await vi.advanceTimersByTimeAsync(5000);
  store.setState({ chatSessionId: 'other', isStreaming: false, _streamingMessageId: null });
  await vi.advanceTimersByTimeAsync(30_000);
  expect(store.getState()._holdOutageReleased).toBe(false);

  const s2 = await connect();
  s2.onerror();
  stopChatHoldClock();
  await vi.advanceTimersByTimeAsync(30_000);
  expect(store.getState()._holdOutageReleased).toBe(false);
  ensureChatHoldClock();
});

it('Stop during an outage releases at once and leaves no timer behind', async () => {
  vi.useFakeTimers();
  const s = await connect();
  s.emit(text('half an answer'));
  s.onerror();
  await vi.advanceTimersByTimeAsync(5000);
  expect(drawn()).toEqual([]);
  vi.spyOn(api, 'cancelReply').mockResolvedValue({ cancelled: false });
  await store.getState().stopStreaming();
  expect(store.getState().isStreaming).toBe(false);
  expect(drawn()).toEqual(['half an answer']);
  await vi.advanceTimersByTimeAsync(30_000);
  expect(store.getState()._holdOutageReleased).toBe(false);
});

it('Stop shows the text written so far, in one piece', async () => {
  const s = await connect();
  s.emit(text('half an answer'));
  expect(drawn()).toEqual([]);
  vi.spyOn(api, 'cancelReply').mockResolvedValue({ cancelled: false });
  await store.getState().stopStreaming();
  expect(drawn()).toEqual(['half an answer']);
});

describe('opening a chat while a turn runs on another device', () => {
  const msg = (id: string, role: string, content: object[], created: number) => ({ id, role, created, content });
  const U = msg('u', 'user', [{ type: 'text', text: 'start the scanner' }], 1);
  const NOTE = "The scanner isn't running, so I'm starting it now";
  const NOTE_AND_CALL = msg('step', 'assistant', [{ type: 'text', text: NOTE },
    { type: 'toolRequest', id: 't1', toolCall: { status: 'success', value: { name: 'shell', arguments: {} } } }], 2);
  const ANSWER = msg('done', 'assistant', [{ type: 'text', text: 'It is running now.' }], 3);
  const fresh = new Date().toISOString();
  function open(conversation: object[], extra: object = {}) {
    store.setState({
      chatSessionId: 'session', isStreaming: false, _streamingMessageId: null, _activeRequestId: null, chatMessages: [],
      chatActiveKnown: false, _holdAttachPending: false, _holdShown: {}, chatHistoryLoaded: false, _holdOutageReleased: false, _lastEventSessionId: 'session',
      loadSkills: vi.fn(), loadProposals: vi.fn(), loadSessionMessages: realLoad,
    });
    vi.spyOn(api, 'getSession').mockResolvedValue({ id: 'session', updated_at: fresh, conversation, ...extra } as never);
  }
  const bubbles = () => view().filter(m => m.role === 'assistant' && m.content);

  it('the very first draw already holds: the daemon reports the running request with the session', async () => {
    open([U, NOTE_AND_CALL], { active_request_ids: ['req-open-1'] });
    await store.getState().loadSessionMessages('session');
    // One update carried the rows and the hold: nothing was drawn before it.
    expect(store.getState().isStreaming).toBe(true);
    expect(store.getState()._activeRequestId).toBe('req-open-1');
    expect(bubbles()).toEqual([]);
    expect(notes()).toEqual([NOTE]);
  });

  it('an older daemon: load, then connect, then ActiveRequests: the note is never in a bubble', async () => {
    open([U, NOTE_AND_CALL]); // no active_request_ids field
    await store.getState().loadSessionMessages('session');
    expect(bubbles()).toEqual([]);
    vi.stubGlobal('EventSource', Stream);
    vi.spyOn(api, 'sessionEventsUrl').mockResolvedValue('http://test/');
    await store.getState().connectSession('session');
    expect(bubbles()).toEqual([]);
    current().emit({ type: 'ActiveRequests', request_ids: ['req-open-2'] });
    expect(store.getState().isStreaming).toBe(true);
    expect(bubbles()).toEqual([]);
    expect(notes()).toEqual([NOTE]);
  });

  it('a finished chat that changed seconds ago neither blinks nor jumps', async () => {
    open([U, NOTE_AND_CALL, ANSWER], { active_request_ids: [] });
    const seen: unknown[] = [];
    const stop = store.subscribe(() => seen.push(selectDisplayChat(store.getState())));
    await store.getState().loadSessionMessages('session');
    stop();
    expect(store.getState().isStreaming).toBe(false);
    expect(view()).toBe(store.getState().chatMessages); // untouched rows
    // Every draw after the rows landed shows the answer.
    expect(seen.every(rows => (rows as ChatMessage[]).length === 0 || (rows as ChatMessage[]).some(m => m.content === 'It is running now.'))).toBe(true);
  });

  it('text already on screen is not hidden when a turn is adopted', async () => {
    open([U, msg('seen', 'assistant', [{ type: 'text', text: 'Already shown' }], 2)], { active_request_ids: [] });
    await store.getState().loadSessionMessages('session');
    expect(drawn()).toEqual(['Already shown']);
    // The other device's message arrives; the same row is still read.
    vi.spyOn(api, 'getSession').mockResolvedValue({ id: 'session', updated_at: fresh, active_request_ids: ['req-2'],
      conversation: [U, msg('seen', 'assistant', [{ type: 'text', text: 'Already shown' }], 2), msg('new', 'assistant', [{ type: 'text', text: 'Brand new words' }], 3)] } as never);
    await store.getState().loadSessionMessages('session', { quiet: true });
    expect(drawn()).toEqual(['Already shown']);
  });

  it('a request that just finished is not adopted again from ActiveRequests or a session read', async () => {
    const s = await connect();
    s.emit(finish('req-1'));
    s.emit({ type: 'ActiveRequests', request_ids: ['req-1'] });
    expect(store.getState().isStreaming).toBe(false);
    open([U, ANSWER], { active_request_ids: ['req-1'] });
    await store.getState().loadSessionMessages('session');
    expect(store.getState().isStreaming).toBe(false);
  });
});

it('a held turn whose stream went silent is ended when the daemon says it is over', async () => {
  vi.useFakeTimers();
  const s = await connect();
  s.emit(text('the whole answer'));
  expect(drawn()).toEqual([]);
  const activity = vi.spyOn(api, 'getSessionActivity').mockResolvedValue({ active_request_ids: [] });
  await vi.advanceTimersByTimeAsync(14_000);
  expect(activity).not.toHaveBeenCalled(); // frames were recent enough
  store.setState({ connectionStatus: 'connected' });
  await vi.advanceTimersByTimeAsync(12_000);
  expect(activity).toHaveBeenCalled();
  expect(store.getState().isStreaming).toBe(false);
  expect(drawn()).toEqual(['the whole answer']);
});

it('the backstop never ends our own turn while its reply POST is still in flight', async () => {
  vi.useFakeTimers();
  const s = await connect();
  s.emit(text('words'));
  store.setState({ _activeRequestId: null }); // request id not returned yet
  const activity = vi.spyOn(api, 'getSessionActivity').mockResolvedValue({ active_request_ids: [] });
  await vi.advanceTimersByTimeAsync(40_000);
  expect(activity).not.toHaveBeenCalled();
  expect(store.getState().isStreaming).toBe(true);
});

it('an Error with no request id does not mark any request finished', async () => {
  const s = await connect();
  store.setState({ _activeRequestId: 'req-err-x' });
  s.emit({ type: 'Error', error: 'Client too far behind' });
  expect(store.getState().isStreaming).toBe(false);
  s.emit({ type: 'ActiveRequests', request_ids: ['req-err-x'] });
  expect(store.getState().isStreaming).toBe(true);
});

it('an Error ends the hold and shows the text so far beside the error', async () => {
  const s = await connect();
  s.emit(text('before the failure'));
  s.emit({ type: 'Error', error: 'provider down', request_id: 'req-1' });
  expect(store.getState().isStreaming).toBe(false);
  expect(drawn()).toEqual(['before the failure']);
  expect(view()[view().length - 1].content).toContain('provider down');
});

// ---------------------------------------------------------------------------
// Ending a turn this window only adopted, and the words Stop leaves unsaved.
// ---------------------------------------------------------------------------
describe('the end of an adopted turn', () => {
  const dm = (id: string, role: string, content: object[], created: number) => ({ id, role, created, content });
  const NOTE = "The scanner isn't running, so I'm starting it now";
  const U = dm('u', 'user', [{ type: 'text', text: 'start the scanner' }], 1);
  const STEP = dm('step', 'assistant', [{ type: 'text', text: NOTE },
    { type: 'toolRequest', id: 't1', toolCall: { status: 'success', value: { name: 'shell', arguments: {} } } }], 2);
  const ANS = dm('done', 'assistant', [{ type: 'text', text: 'It is running now.' }], 3);
  const noteBubbles = () => view().filter(m => m.role === 'assistant' && m.content.includes(NOTE));

  /** A window that adopted request `id` from a session read, with the stream open. */
  async function adopted(id: string) {
    const s = await connect({ own: false });
    store.setState({ loadSessionMessages: realLoad, _activeRequestId: null, isStreaming: false, chatHistoryLoaded: true, _lastEventSessionId: 'session' });
    const getSession = vi.spyOn(api, 'getSession').mockResolvedValue({ id: 'session', updated_at: new Date().toISOString(), conversation: [U, STEP], active_request_ids: [id] } as never);
    await store.getState().loadSessionMessages('session', { quiet: true });
    expect(store.getState().isStreaming).toBe(true);
    expect(noteBubbles()).toEqual([]);
    return { s, getSession };
  }
  /** The next session read answers only when `release` is called. */
  const pending: Array<() => void> = [];
  function deferRead(getSession: ReturnType<typeof vi.spyOn>, conversation: object[], ids: string[] = []) {
    let release: () => void = () => {};
    getSession.mockImplementation((() => new Promise(resolve => {
      release = () => resolve({ id: 'session', updated_at: new Date().toISOString(), conversation, active_request_ids: ids });
      pending.push(release);
    })) as never);
    return () => release();
  }
  // A failing test must not leave a read waiting for the next one.
  afterEach(() => { while (pending.length) pending.pop()!(); });
  const flush = () => new Promise(r => setTimeout(r, 0));

  it('its Finish does not draw the old note before the fresh rows land', async () => {
    const { s, getSession } = await adopted('req-end-1');
    const release = deferRead(getSession, [U, STEP, ANS]);
    s.emit(finish('req-end-1'));
    await flush();
    expect(store.getState().isStreaming).toBe(true); // still held
    expect(noteBubbles()).toEqual([]);
    release();
    await flush();
    expect(store.getState().isStreaming).toBe(false);
    expect(store.getState()._activeRequestId).toBeNull();
    expect(view().filter(m => m.role === 'assistant').map(m => m.content)).toEqual([NOTE, 'It is running now.']);
  });

  it('the daemon saying it is over (the poll) is read the same way', async () => {
    const { getSession } = await adopted('req-end-2');
    vi.spyOn(api, 'getSessionActivity').mockResolvedValue({ active_request_ids: [] });
    const release = deferRead(getSession, [U, STEP, ANS]);
    await store.getState().checkTurnStillRunning();
    await flush();
    expect(store.getState().isStreaming).toBe(true);
    expect(noteBubbles()).toEqual([]);
    release();
    await flush();
    expect(store.getState().isStreaming).toBe(false);
    expect(drawn()).toContain('It is running now.');
  });

  it('a queued turn B already running when A is read back is held, not released', async () => {
    const { s, getSession } = await adopted('req-A2');
    const release = deferRead(getSession, [U, STEP, ANS, dm('u2', 'user', [{ type: 'text', text: 'and again' }], 4), dm('stepB', 'assistant', [{ type: 'text', text: 'Starting the printer now' },
      { type: 'toolRequest', id: 't2', toolCall: { status: 'success', value: { name: 'shell', arguments: {} } } }], 5)], ['req-B2']);
    s.emit(finish('req-A2'));
    await flush();
    release();
    await flush();
    expect(store.getState().isStreaming).toBe(true);
    expect(store.getState()._activeRequestId).toBe('req-B2');
    expect(view().some(m => m.content.includes('Starting the printer'))).toBe(false); // B's note stays held
  });

  it('a newer read replaces the one that ends the turn: a failure of the first does not end the hold', async () => {
    const { s, getSession } = await adopted('req-end-4');
    let failFirst!: (e: Error) => void;
    getSession.mockImplementationOnce((() => new Promise((_, reject) => { failFirst = reject; })) as never);
    s.emit(finish('req-end-4'));
    await flush();
    // The poll's read starts while the first is in flight and has not answered.
    const release = deferRead(getSession, [U, STEP, ANS]);
    void store.getState().loadSessionMessages('session');
    await flush();
    vi.spyOn(console, 'error').mockImplementation(() => {});
    failFirst(new Error('offline'));
    await flush();
    expect(store.getState().isStreaming).toBe(true);
    expect(noteBubbles()).toEqual([]);
    release();
    await flush();
    expect(store.getState().isStreaming).toBe(false);
  });

  for (const order of ['the Finish read first', 'the plain read first'] as const) {
    it(`an older daemon: a plain read starting during the Finish read does not strand the hold (${order})`, async () => {
      const s = await connect({ own: false });
      store.setState({ loadSessionMessages: realLoad, _activeRequestId: null, isStreaming: false, chatHistoryLoaded: true, _lastEventSessionId: 'session', chatActiveKnown: false });
      const old = (conversation: object[]) => ({ id: 'session', updated_at: new Date().toISOString(), conversation }); // no active_request_ids
      const getSession = vi.spyOn(api, 'getSession').mockResolvedValue(old([U, STEP]) as never);
      vi.spyOn(api, 'getSessionActivity').mockRejectedValue(Object.assign(new Error('Not Found'), { status: 404 }));
      await store.getState().loadSessionMessages('session', { quiet: true });
      s.emit({ type: 'ActiveRequests', request_ids: ['req-old-' + order.length] });
      expect(store.getState().isStreaming).toBe(true);
      const releases: Array<() => void> = [];
      getSession.mockImplementation((() => new Promise(res => { releases.push(() => res(old([U, STEP, ANS]))); pending.push(() => res(old([U, STEP, ANS]))); })) as never);
      s.emit(finish('req-old-' + order.length));
      void store.getState().loadSessionMessages('session');
      await flush();
      expect(releases).toHaveLength(2);
      const [a, b] = order === 'the Finish read first' ? [0, 1] : [1, 0];
      releases[a](); await flush(); releases[b](); await flush(); await flush();
      expect(store.getState().isStreaming).toBe(false);
      expect(view().filter(m => m.role === 'assistant').map(m => m.content)).toContain('It is running now.');
    });
  }

  it('a failed read still ends the turn', async () => {
    const { s, getSession } = await adopted('req-end-3');
    getSession.mockRejectedValue(new Error('offline'));
    vi.spyOn(console, 'error').mockImplementation(() => {});
    s.emit(finish('req-end-3'));
    await flush();
    await flush();
    expect(store.getState().isStreaming).toBe(false);
    expect(store.getState()._activeRequestId).toBeNull();
  });

  it('a different request running while we follow another: follow it and read once', async () => {
    const { getSession } = await adopted('req-A');
    vi.spyOn(api, 'getSessionActivity').mockResolvedValue({ active_request_ids: ['req-B'] });
    getSession.mockClear();
    await store.getState().checkTurnStillRunning();
    await flush();
    expect(store.getState()._activeRequestId).toBe('req-B');
    expect(getSession).toHaveBeenCalledTimes(1);
    expect(store.getState().isStreaming).toBe(true);
  });

  it('reasoning that was on screen when the turn was adopted stays on screen', async () => {
    const s = await connect({ own: false });
    store.setState({ isStreaming: false, _activeRequestId: null, chatActiveKnown: true,
      chatMessages: [
        { id: 'u', role: 'user', content: 'go', timestamp: '2026-01-01T00:00:00.000Z' },
        { id: 'a', role: 'assistant', content: 'Seen words', thinking: 'seen reasoning', timestamp: '2026-01-01T00:00:01.000Z' },
      ] });
    // The whole chat is on screen when the frame says a turn is running.
    s.emit({ type: 'ActiveRequests', request_ids: ['req-think'] });
    expect(store.getState().isStreaming).toBe(true);
    // More reasoning arrives for that row: only what was drawn stays drawn.
    store.setState(st => ({ chatMessages: st.chatMessages.map(m => m.id === 'a' ? { ...m, thinking: 'seen reasoning and more' } : m) }));
    const a = view().find(m => m.id === 'a')!;
    expect(a.content).toBe('Seen words');
    expect(a.thinking).toBe('seen reasoning');
  });
});
