/**
 * Chat Stop/interrupt button — store-logic tests.
 *
 * Covers the wiring that lets the composer's Stop button cancel an in-flight
 * turn, and the ActiveRequests truth signal in BOTH directions (C1/C4): a
 * non-empty list adopts the request_id AND streaming state (a mid-turn attach
 * gets an honest composer + Stop button); an EMPTY list reconciles to idle —
 * it is the daemon's only "nothing is running" signal after a turn died
 * without a terminal frame (e.g. daemon restart). stopStreaming acts on the
 * cancel endpoint's honest {cancelled} answer: false means no terminal frame
 * is coming, so streaming state is reconciled immediately. Terminal events
 * (Finish/Error) still clear the tracked id so the UI returns to idle.
 * `./api` is mocked so no network is touched; the store's own reload helpers are
 * stubbed via setState so the Finish side-effect cascade stays out of the way.
 */

import { describe, expect, it, vi, beforeEach } from 'vitest';
import type { SSEEvent, TokenState } from './api';

const { cancelReply, getSession } = vi.hoisted(() => ({
  cancelReply: vi.fn((_sessionId: string, _requestId: string) =>
    Promise.resolve({ cancelled: true })),
  getSession: vi.fn(),
}));

vi.mock('./api', () => ({
  api: { cancelReply, getSession, sendReply: vi.fn() },
  apiFetch: vi.fn(),
  extractText: (msg: { content?: Array<{ type: string; text?: string }> }) =>
    (msg.content ?? []).filter(c => c.type === 'text').map(c => c.text ?? '').join(''),
  extractSystemNotice: vi.fn(() => null),
  extractThinking: vi.fn(() => ''),
  hasToolActivity: vi.fn(() => false),
  fileToBase64: vi.fn(),
  readerIngest: vi.fn(),
}));

// Imported AFTER the mock is registered (vi.mock is hoisted above imports).
import { useCommandCenter } from './store';
const storeActions = {
  loadSessionMessages: useCommandCenter.getState().loadSessionMessages,
  loadProposals: useCommandCenter.getState().loadProposals,
  loadSkills: useCommandCenter.getState().loadSkills,
};

function tokenState(): TokenState {
  return {
    inputTokens: 0, outputTokens: 0, totalTokens: 0,
    accumulatedInputTokens: 0, accumulatedOutputTokens: 0, accumulatedTotalTokens: 0,
    costUsd: 0, accumulatedCostUsd: 0, cacheSavingsUsd: 0, contextPercent: null, model: '',
  };
}

beforeEach(() => {
  cancelReply.mockReset();
  cancelReply.mockResolvedValue({ cancelled: true });
  getSession.mockReset();
  useCommandCenter.setState({
    isStreaming: false,
    _activeRequestId: null,
    _streamingMessageId: null,
    _explicitStopAttempt: null,
    chatSessionId: null,
    chatMessages: [],
    loadSessionMessages: storeActions.loadSessionMessages,
    loadProposals: storeActions.loadProposals,
    loadSkills: storeActions.loadSkills,
  });
});

describe('active request tracking', () => {
  it('adopts the request_id AND streaming state from an ActiveRequests frame (mid-turn attach)', () => {
    // A window connecting mid-turn (reload, detached dock) must show an honest
    // composer: Stop button present, send disabled — not an idle input whose
    // send would 400 against the busy session (C4).
    const frame: SSEEvent = { type: 'ActiveRequests', request_ids: ['req-abc'] };
    useCommandCenter.getState().handleSessionEvent(frame);
    const s = useCommandCenter.getState();
    expect(s._activeRequestId).toBe('req-abc');
    expect(s.isStreaming).toBe(true);
  });

  it('keeps the streaming placeholder across a mid-turn reconnect adopt', () => {
    // Same-window reconnect: the placeholder bubble keeps receiving deltas.
    useCommandCenter.setState({ isStreaming: true, _streamingMessageId: 'msg-stream', _activeRequestId: 'req-old' });
    const frame: SSEEvent = { type: 'ActiveRequests', request_ids: ['req-old'] };
    useCommandCenter.getState().handleSessionEvent(frame);
    expect(useCommandCenter.getState()._streamingMessageId).toBe('msg-stream');
  });

  it('reconciles to idle on an EMPTY ActiveRequests list (turn died without a terminal frame)', () => {
    // Daemon restarted mid-turn: fresh bus, empty replay, no Finish/Error is
    // ever coming. The empty list is the only "nothing is running" signal —
    // acting on it is what un-wedges the composer (C1).
    useCommandCenter.setState({ isStreaming: true, _activeRequestId: 'req-dead', _streamingMessageId: 'msg-x' });
    const frame: SSEEvent = { type: 'ActiveRequests', request_ids: [] };
    useCommandCenter.getState().handleSessionEvent(frame);
    const s = useCommandCenter.getState();
    expect(s.isStreaming).toBe(false);
    expect(s._activeRequestId).toBeNull();
    expect(s._streamingMessageId).toBeNull();
  });

  it('does NOT reconcile on an empty list while the reply POST is still in flight', () => {
    // isStreaming set optimistically, request_id not yet returned: the server
    // may simply not have registered the request when the frame was emitted.
    // A racing reconnect must not kill a turn that is being born.
    useCommandCenter.setState({ isStreaming: true, _activeRequestId: null, _streamingMessageId: 'msg-y' });
    const frame: SSEEvent = { type: 'ActiveRequests', request_ids: [] };
    useCommandCenter.getState().handleSessionEvent(frame);
    const s = useCommandCenter.getState();
    expect(s.isStreaming).toBe(true);
    expect(s._streamingMessageId).toBe('msg-y');
  });

  it('treats Finish reason stop as an ordinary paced completion without a confirmed Stop', () => {
    useCommandCenter.setState({
      isStreaming: true,
      _activeRequestId: 'req-1',
      _streamingMessageId: 'live-stop',
      chatMessages: [{
        id: 'live-stop', role: 'assistant', content: 'visible reply', timestamp: new Date(1).toISOString(),
      }],
      chatSessionId: 's1',
      // Neutralize the Finish side-effect cascade (skills/proposals/transcript reload).
      loadProposals: vi.fn(),
      loadSkills: vi.fn(),
      loadSessionMessages: vi.fn(() => Promise.resolve()),
    });
    const frame: SSEEvent = { type: 'Finish', reason: 'stop', token_state: tokenState() };
    useCommandCenter.getState().handleSessionEvent(frame);
    const s = useCommandCenter.getState();
    expect(s.isStreaming).toBe(false);
    expect(s._activeRequestId).toBeNull();
    expect(s.chatMessages[0].paceInitialVisibleChars).toBeUndefined();
    expect(s.loadSessionMessages).toHaveBeenCalledWith('s1', {
      retainMessageId: 'live-stop', paceSegments: true,
    });
  });

  it('reveals only after the matching cancel is confirmed and its Finish arrives', async () => {
    const loadSessionMessages = vi.fn(() => Promise.resolve());
    useCommandCenter.setState({
      isStreaming: true,
      _activeRequestId: 'req-9',
      _streamingMessageId: 'live-stop',
      chatSessionId: 'sess-1',
      chatMessages: [{ id: 'live-stop', role: 'assistant', content: 'partial answer', timestamp: new Date(1).toISOString() }],
      loadProposals: vi.fn(), loadSkills: vi.fn(), loadSessionMessages,
    });
    expect(await useCommandCenter.getState().stopStreaming()).toBe(true);
    useCommandCenter.getState().handleSessionEvent({ type: 'Finish', reason: 'stop', token_state: tokenState() });
    const state = useCommandCenter.getState();
    expect(state.chatMessages[0].paceInitialVisibleChars).toBe('partial answer'.length);
    expect(loadSessionMessages).toHaveBeenCalledWith('sess-1', {
      retainMessageId: 'live-stop', paceSegments: false,
    });
  });

  it('keeps a Finish paced when it beats the cancel response, then reveals on confirmed cancel', async () => {
    let resolveCancel!: (value: { cancelled: boolean }) => void;
    cancelReply.mockImplementationOnce(() => new Promise(resolve => { resolveCancel = resolve; }));
    const loadSessionMessages = vi.fn(() => Promise.resolve());
    useCommandCenter.setState({
      isStreaming: true,
      _activeRequestId: 'req-race',
      _streamingMessageId: 'live-race',
      chatSessionId: 'sess-1',
      chatMessages: [{ id: 'live-race', role: 'assistant', content: 'race answer', timestamp: new Date(1).toISOString() }],
      loadProposals: vi.fn(), loadSkills: vi.fn(), loadSessionMessages,
    });
    const stopping = useCommandCenter.getState().stopStreaming();
    useCommandCenter.getState().handleSessionEvent({ type: 'Finish', reason: 'stop', token_state: tokenState() });
    expect(useCommandCenter.getState().chatMessages[0].paceInitialVisibleChars).toBeUndefined();
    expect(loadSessionMessages).toHaveBeenLastCalledWith('sess-1', {
      retainMessageId: 'live-race', paceSegments: true,
    });
    resolveCancel({ cancelled: true });
    expect(await stopping).toBe(true);
    expect(useCommandCenter.getState().chatMessages[0].paceInitialVisibleChars).toBe('race answer'.length);
    expect(loadSessionMessages).toHaveBeenLastCalledWith('sess-1', {
      retainMessageId: 'live-race', paceSegments: false,
    });
  });

  it('does not reveal a completed turn when a late cancel says it was not cancelled', async () => {
    let resolveCancel!: (value: { cancelled: boolean }) => void;
    cancelReply.mockImplementationOnce(() => new Promise(resolve => { resolveCancel = resolve; }));
    const loadSessionMessages = vi.fn(() => Promise.resolve());
    useCommandCenter.setState({
      isStreaming: true,
      _activeRequestId: 'req-race',
      _streamingMessageId: 'live-race',
      chatSessionId: 'sess-1',
      chatMessages: [{ id: 'live-race', role: 'assistant', content: 'normal answer', timestamp: new Date(1).toISOString() }],
      loadProposals: vi.fn(), loadSkills: vi.fn(), loadSessionMessages,
    });
    const stopping = useCommandCenter.getState().stopStreaming();
    useCommandCenter.getState().handleSessionEvent({ type: 'Finish', reason: 'stop', token_state: tokenState() });
    resolveCancel({ cancelled: false });
    expect(await stopping).toBe(false);
    expect(useCommandCenter.getState().chatMessages[0].paceInitialVisibleChars).toBeUndefined();
    expect(loadSessionMessages).toHaveBeenLastCalledWith('sess-1', {
      retainMessageId: 'live-race', paceSegments: true,
    });
  });

  it('reveals authoritative segments after Finish already replaced the stream row', async () => {
    let resolveCancel!: (value: { cancelled: boolean }) => void;
    cancelReply.mockImplementationOnce(() => new Promise(resolve => { resolveCancel = resolve; }));
    const conversation = [
      { id: 'user-1', role: 'user', created: 1, content: [{ type: 'text', text: 'question' }] },
      { id: 'assistant-1', role: 'assistant', created: 2, content: [{ type: 'text', text: 'first segment' }] },
      { id: 'assistant-2', role: 'assistant', created: 3, content: [{ type: 'text', text: 'second segment' }] },
    ];
    getSession.mockResolvedValue({ id: 'sess-1', conversation });
    useCommandCenter.setState({
      isStreaming: true,
      _activeRequestId: 'req-segments',
      _streamingMessageId: 'live-aggregate',
      chatSessionId: 'sess-1',
      chatMessages: [{ id: 'live-aggregate', role: 'assistant', content: 'first segment second segment', timestamp: new Date(1).toISOString() }],
      loadProposals: vi.fn(), loadSkills: vi.fn(),
    });
    const stopping = useCommandCenter.getState().stopStreaming();
    useCommandCenter.getState().handleSessionEvent({ type: 'Finish', reason: 'stop', token_state: tokenState() });
    await vi.waitFor(() => expect(useCommandCenter.getState().chatMessages.map(m => m.id)).toEqual(['user-1', 'assistant-1', 'assistant-2']));
    expect(useCommandCenter.getState().chatMessages.slice(1).map(m => m.paceInitialVisibleChars)).toEqual([0, 0]);

    resolveCancel({ cancelled: true });
    expect(await stopping).toBe(true);
    await vi.waitFor(() => {
      expect(getSession).toHaveBeenCalledTimes(2);
      expect(useCommandCenter.getState().chatMessages.slice(1).map(m => m.paceInitialVisibleChars)).toEqual([
        'first segment'.length, 'second segment'.length,
      ]);
    });
    const messages = useCommandCenter.getState().chatMessages;
    expect(messages.map(m => m.id)).toEqual(['user-1', 'assistant-1', 'assistant-2']);
    expect(messages.slice(1).map(m => m.paceInitialVisibleChars)).toEqual([
      'first segment'.length, 'second segment'.length,
    ]);
    expect(getSession).toHaveBeenCalledTimes(2);
  });

  it('does not reveal on a failed cancel even if Finish arrived while it was pending', async () => {
    let rejectCancel!: (error: Error) => void;
    cancelReply.mockImplementationOnce(() => new Promise((_resolve, reject) => { rejectCancel = reject; }));
    const loadSessionMessages = vi.fn(() => Promise.resolve());
    useCommandCenter.setState({
      isStreaming: true,
      _activeRequestId: 'req-reject',
      _streamingMessageId: 'live-reject',
      chatSessionId: 'sess-1',
      chatMessages: [{ id: 'live-reject', role: 'assistant', content: 'ordinary completion', timestamp: new Date(1).toISOString() }],
      loadProposals: vi.fn(), loadSkills: vi.fn(), loadSessionMessages,
    });
    const stopping = useCommandCenter.getState().stopStreaming();
    useCommandCenter.getState().handleSessionEvent({ type: 'Finish', reason: 'stop', token_state: tokenState() });
    rejectCancel(new Error('cancel network failure'));
    await expect(stopping).rejects.toThrow('cancel network failure');
    const current = useCommandCenter.getState();
    expect(current._explicitStopAttempt).toBeNull();
    expect(current.chatMessages[0].paceInitialVisibleChars).toBeUndefined();
    expect(loadSessionMessages).toHaveBeenCalledWith('sess-1', {
      retainMessageId: 'live-reject', paceSegments: true,
    });
    expect(loadSessionMessages).not.toHaveBeenCalledWith('sess-1', {
      retainMessageId: 'live-reject', paceSegments: false,
    });
  });

  it('ignores a late cancel response after switching sessions and starting another turn', async () => {
    let resolveCancel!: (value: { cancelled: boolean }) => void;
    cancelReply.mockImplementationOnce(() => new Promise(resolve => { resolveCancel = resolve; }));
    const stoppingState = {
      isStreaming: true,
      _activeRequestId: 'req-old',
      _streamingMessageId: 'old-stream',
      chatSessionId: 'sess-old',
      chatMessages: [{ id: 'old-stream', role: 'assistant' as const, content: 'old answer', timestamp: new Date(1).toISOString() }],
    };
    useCommandCenter.setState(stoppingState);
    const stopping = useCommandCenter.getState().stopStreaming();
    useCommandCenter.setState({
      chatSessionId: 'sess-new',
      isStreaming: true,
      _activeRequestId: 'req-new',
      _streamingMessageId: 'new-stream',
      _explicitStopAttempt: null,
      chatMessages: [{ id: 'new-stream', role: 'assistant', content: 'new answer', timestamp: new Date(2).toISOString() }],
    });
    resolveCancel({ cancelled: false });
    expect(await stopping).toBe(false);
    const current = useCommandCenter.getState();
    expect(current.chatSessionId).toBe('sess-new');
    expect(current._activeRequestId).toBe('req-new');
    expect(current.isStreaming).toBe(true);
    expect(current.chatMessages[0].paceInitialVisibleChars).toBeUndefined();
  });

  it('clears the active request_id on an Error frame', () => {
    useCommandCenter.setState({ isStreaming: true, _activeRequestId: 'req-2' });
    const frame: SSEEvent = { type: 'Error', error: 'boom' };
    useCommandCenter.getState().handleSessionEvent(frame);
    const s = useCommandCenter.getState();
    expect(s.isStreaming).toBe(false);
    expect(s._activeRequestId).toBeNull();
  });
});

describe('stopStreaming', () => {
  it('POSTs cancel for the active request while streaming and reports it', async () => {
    useCommandCenter.setState({ isStreaming: true, chatSessionId: 'sess-1', _activeRequestId: 'req-9' });
    const issued = await useCommandCenter.getState().stopStreaming();
    expect(issued).toBe(true);
    expect(cancelReply).toHaveBeenCalledWith('sess-1', 'req-9');
    // A real cancel settles via the daemon's terminal Finish — streaming stays
    // on until it lands (resetting early would race the request slot).
    expect(useCommandCenter.getState().isStreaming).toBe(true);
  });

  it('reconciles to idle when the daemon says nothing was cancelled (stale id)', async () => {
    // {cancelled:false}: the turn already ended or the daemon restarted — no
    // terminal frame is coming, so waiting would spin the Stop button forever.
    cancelReply.mockResolvedValueOnce({ cancelled: false });
    useCommandCenter.setState({
      isStreaming: true,
      chatSessionId: 'sess-1',
      _activeRequestId: 'req-gone',
      _streamingMessageId: 'msg-z',
      chatMessages: [{ id: 'msg-z', role: 'assistant', content: 'partial answer', timestamp: new Date(1).toISOString() }],
    });
    const issued = await useCommandCenter.getState().stopStreaming();
    expect(issued).toBe(false);
    const s = useCommandCenter.getState();
    expect(s.isStreaming).toBe(false);
    expect(s._activeRequestId).toBeNull();
    expect(s._streamingMessageId).toBeNull();
    expect(s.chatMessages[0].paceInitialVisibleChars).toBe('partial answer'.length);
  });

  it('is a no-op (returns false) when not streaming', async () => {
    useCommandCenter.setState({ isStreaming: false, chatSessionId: 'sess-1', _activeRequestId: 'req-9' });
    const issued = await useCommandCenter.getState().stopStreaming();
    expect(issued).toBe(false);
    expect(cancelReply).not.toHaveBeenCalled();
  });

  it('is a no-op (returns false) when the request_id has not landed yet', async () => {
    useCommandCenter.setState({ isStreaming: true, chatSessionId: 'sess-1', _activeRequestId: null });
    const issued = await useCommandCenter.getState().stopStreaming();
    expect(issued).toBe(false);
    expect(cancelReply).not.toHaveBeenCalled();
  });

  it('propagates a cancel failure so the caller can re-enable Stop', async () => {
    cancelReply.mockRejectedValueOnce(new Error('HTTP 404'));
    useCommandCenter.setState({ isStreaming: true, chatSessionId: 'sess-1', _activeRequestId: 'req-9' });
    await expect(useCommandCenter.getState().stopStreaming()).rejects.toThrow('HTTP 404');
  });
});
