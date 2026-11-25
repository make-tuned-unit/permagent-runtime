/** A tool call is shown when it starts and gets its result when the response frame lands (live, before Finish). */
import { describe, expect, it, vi, beforeEach } from 'vitest';
import type { SSEEvent } from './api';

vi.mock('./api', () => ({
  api: { getSession: vi.fn(), sendReply: vi.fn() },
  apiFetch: vi.fn(),
  extractText: (msg: { content?: Array<{ type: string; text?: string }> }) =>
    (msg.content ?? []).filter(c => c.type === 'text').map(c => c.text ?? '').join(''),
  extractSystemNotice: vi.fn(() => null),
  extractThinking: vi.fn(() => ''),
  hasToolActivity: (msg: { content?: Array<{ type: string }> }) =>
    (msg.content ?? []).some(c => c.type === 'toolRequest' || c.type === 'toolResponse' || c.type === 'toolConfirmationRequest'),
  fileToBase64: vi.fn(),
  readerIngest: vi.fn(),
}));

import { useCommandCenter } from './store';

const frame = (role: 'assistant' | 'user', content: unknown[]): SSEEvent =>
  ({ type: 'Message', message: { id: 'srv', role, created: 1, content, metadata: { userVisible: true, agentVisible: true } } } as unknown as SSEEvent);

describe('live tool calls on the streaming message', () => {
  beforeEach(() => {
    useCommandCenter.setState({
      chatSessionId: 's1', isStreaming: true, _streamingMessageId: 'live-1',
      chatMessages: [{ id: 'live-1', role: 'assistant', content: '', timestamp: new Date().toISOString() }],
    } as never);
  });

  it('adds a call without a result on its request, then joins the result by id once', () => {
    const { handleSessionEvent } = useCommandCenter.getState();
    handleSessionEvent(frame('assistant', [{ type: 'toolRequest', id: 'tc1', toolCall: { status: 'success', value: { name: 'developer__shell', arguments: { command: 'ls' } } } }]));
    let call = useCommandCenter.getState().chatMessages[0].tool_calls;
    expect(call).toHaveLength(1);
    expect(call![0]).toMatchObject({ id: 'tc1', name: 'developer__shell' });
    expect(call![0].result).toBeUndefined();

    // the same request again adds nothing
    handleSessionEvent(frame('assistant', [{ type: 'toolRequest', id: 'tc1', toolCall: { value: { name: 'developer__shell', arguments: {} } } }]));
    expect(useCommandCenter.getState().chatMessages[0].tool_calls).toHaveLength(1);

    handleSessionEvent(frame('user', [{ type: 'toolResponse', id: 'tc1', toolResult: { status: 'success', value: { content: [{ type: 'text', text: 'done' }] } } }]));
    call = useCommandCenter.getState().chatMessages[0].tool_calls;
    expect(call![0]).toMatchObject({ result: 'done', success: true });
  });
});

describe('what a live call may claim', () => {
  const req = (id: string) => frame('assistant', [{ type: 'toolRequest', id, toolCall: { status: 'success', value: { name: 'developer__shell', arguments: { command: 'ls' } } } }]);
  const calls = () => useCommandCenter.getState().chatMessages[0].tool_calls ?? [];
  beforeEach(() => {
    useCommandCenter.setState({
      chatSessionId: 's1', isStreaming: true, _streamingMessageId: 'live-1',
      chatMessages: [{ id: 'live-1', role: 'assistant', content: '', timestamp: new Date().toISOString() }],
    } as never);
  });

  it('marks live calls live, and a confirmation frame parks THAT call as awaiting approval', () => {
    const { handleSessionEvent } = useCommandCenter.getState();
    handleSessionEvent(req('a'));
    handleSessionEvent(req('b'));
    expect(calls().map(c => c.live)).toEqual([true, true]);
    handleSessionEvent(frame('assistant', [{ type: 'toolConfirmationRequest', id: 'b', toolName: 'developer__shell', arguments: {}, prompt: null }]));
    expect(calls().map(c => c.awaitingApproval ?? false)).toEqual([false, true]);
    // the answer arrives: the card has a result and is no longer waiting
    handleSessionEvent(frame('user', [{ type: 'toolResponse', id: 'b', toolResult: { status: 'success', value: { content: [{ type: 'text', text: 'ok' }] } } }]));
    expect(calls()[1]).toMatchObject({ result: 'ok', awaitingApproval: false });
  });

  it('a declined call comes back as an error response and finishes as failed', () => {
    const { handleSessionEvent } = useCommandCenter.getState();
    handleSessionEvent(req('a'));
    handleSessionEvent(frame('user', [{ type: 'toolResponse', id: 'a', toolResult: { status: 'error', error: 'denied' } }]));
    expect(calls()[0].success).toBe(false);
  });

  it('a request without an id is not added, and a repeated frame never duplicates a call', () => {
    const { handleSessionEvent } = useCommandCenter.getState();
    handleSessionEvent(frame('assistant', [{ type: 'toolRequest', toolCall: { value: { name: 'x', arguments: {} } } }]));
    expect(calls()).toHaveLength(0);
    handleSessionEvent(req('a')); handleSessionEvent(req('a'));
    expect(calls()).toHaveLength(1);
  });

  it('a call on a message that is not the live one is never marked live, and a confirmation does not touch it', () => {
    useCommandCenter.setState({
      chatMessages: [
        { id: 'hist', role: 'assistant', content: '', timestamp: new Date(1).toISOString(), tool_calls: [{ id: 'old', name: 'developer__shell', arguments: {} }] },
        { id: 'live-1', role: 'assistant', content: '', timestamp: new Date().toISOString() },
      ],
    } as never);
    const { handleSessionEvent } = useCommandCenter.getState();
    handleSessionEvent(req('a'));
    handleSessionEvent(frame('assistant', [{ type: 'toolConfirmationRequest', id: 'old', toolName: 'x', arguments: {}, prompt: null }]));
    const [hist, live] = useCommandCenter.getState().chatMessages;
    expect(hist.tool_calls![0].live).toBeUndefined();
    expect(hist.tool_calls![0].awaitingApproval).toBeUndefined();
    expect(live.tool_calls![0].live).toBe(true);
  });

  it('an Error mid-tool, the daemon dropping the request, or a Finish whose rehydrate fails leaves no call live or awaiting', () => {
    const { handleSessionEvent } = useCommandCenter.getState();
    const open = () => {
      useCommandCenter.setState({ isStreaming: true, _streamingMessageId: 'live-1', _activeRequestId: 'r1', chatMessages: [{ id: 'live-1', role: 'assistant', content: '', timestamp: new Date().toISOString() }] } as never);
      handleSessionEvent(req('a'));
      handleSessionEvent(frame('assistant', [{ type: 'toolConfirmationRequest', id: 'a', toolName: 'x', arguments: {}, prompt: null }]));
      expect(calls()[0]).toMatchObject({ live: true, awaitingApproval: true });
    };
    const flags = () => useCommandCenter.getState().chatMessages.flatMap(m => m.tool_calls ?? []).map(c => [c.live, c.awaitingApproval]);
    open();
    handleSessionEvent({ type: 'Error', error: 'boom' } as never);
    expect(flags()).toEqual([[undefined, undefined]]);
    open();
    handleSessionEvent({ type: 'ActiveRequests', request_ids: [] } as never);
    expect(flags()).toEqual([[undefined, undefined]]);
    open();
    useCommandCenter.setState({ loadSessionMessages: vi.fn(async () => {}), loadProposals: vi.fn(), loadSkills: vi.fn() } as never);
    handleSessionEvent({ type: 'Finish', reason: 'stop' } as never);
    expect(flags()).toEqual([[undefined, undefined]]);
  });
});
