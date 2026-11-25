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
    (msg.content ?? []).some(c => c.type === 'toolRequest' || c.type === 'toolResponse'),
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
