/** @vitest-environment jsdom */
import { beforeEach, describe, expect, it, vi } from 'vitest';

const { getSession, sendReply } = vi.hoisted(() => ({ getSession: vi.fn(), sendReply: vi.fn() }));

vi.mock('./api', () => ({
  api: {
    getSession, sendReply, setCurrentChatSession: vi.fn().mockResolvedValue(undefined),
    getSessions: vi.fn(), getProposals: vi.fn(), getSkills: vi.fn(),
  },
  apiFetch: vi.fn(),
  extractText: (msg: { content?: Array<{ type: string; text?: string }> }) =>
    (msg.content ?? []).filter(c => c.type === 'text').map(c => c.text ?? '').join(''),
  extractSystemNotice: () => null,
  extractThinking: () => '',
  fileToBase64: vi.fn(),
  readerIngest: vi.fn(),
}));

import { recordStreamVisibleContent, useCommandCenter } from './store';

beforeEach(() => {
  getSession.mockReset();
  sendReply.mockReset().mockResolvedValue({ request_id: 'r1' });
  useCommandCenter.setState({
    chatSessionId: 'sess-1',
    chatMessages: [],
    isStreaming: false,
    _streamingMessageId: null,
    _activeRequestId: null,
    ensureSession: vi.fn().mockResolvedValue('sess-1'),
    loadProposals: vi.fn(),
    loadSkills: vi.fn(),
  });
});

describe('live stream/history reconciliation', () => {
  it('ignores an older history response after a new turn starts', async () => {
    let resolve!: (session: unknown) => void;
    getSession.mockImplementationOnce(() => new Promise(r => { resolve = r; }));
    const pendingHistory = useCommandCenter.getState().loadSessionMessages('sess-1');

    await useCommandCenter.getState().sendMessage('new question');
    const liveId = useCommandCenter.getState()._streamingMessageId;
    resolve({ id: 'sess-1', conversation: [{
      id: 'old', role: 'assistant', created: 1, content: [{ type: 'text', text: 'old answer' }],
    }] });
    await pendingHistory;

    const state = useCommandCenter.getState();
    expect(state._streamingMessageId).toBe(liveId);
    expect(state.chatMessages.some(m => m.id === liveId)).toBe(true);
    expect(state.chatMessages.some(m => m.content === 'old answer')).toBe(false);
  });

  it('does not let a quiet poll supersede a Finish load or leave history marked pending', async () => {
    let resolve!: (session: unknown) => void;
    getSession.mockImplementationOnce(() => new Promise(r => { resolve = r; }));
    const finishLoad = useCommandCenter.getState().loadSessionMessages('sess-1');
    expect(useCommandCenter.getState().chatHistoryLoaded).toBe(false);

    await useCommandCenter.getState().loadSessionMessages('sess-1', { quiet: true });
    expect(getSession).toHaveBeenCalledTimes(1);
    resolve({ id: 'sess-1', conversation: [{
      id: 'final', role: 'assistant', created: 1, content: [{ type: 'text', text: 'finished reply' }],
    }] });
    await finishLoad;

    expect(useCommandCenter.getState().chatHistoryLoaded).toBe(true);
    expect(useCommandCenter.getState().chatMessages.map(m => m.content)).toEqual(['finished reply']);
  });

  it('preserves authoritative multi-segment tool and prose records without duplicating the live aggregate', async () => {
    useCommandCenter.setState({
      chatMessages: [{ id: 'live-turn', role: 'assistant', content: 'before\n\nafter', timestamp: new Date(3000).toISOString() }],
    });
    recordStreamVisibleContent('live-turn', 'before\n\n');
    getSession.mockResolvedValueOnce({
      id: 'sess-1',
      conversation: [
        { id: 'before', role: 'assistant', created: 1, content: [{ type: 'text', text: 'before' }] },
        { id: 'tool', role: 'assistant', created: 2, content: [{
          type: 'toolRequest', id: 'tool-1', toolCall: { name: 'shell', arguments: { command: 'pwd' } },
        }] },
        { id: 'tool-result', role: 'user', created: 3, content: [{
          type: 'toolResponse', id: 'tool-1', toolResult: { status: 'success', value: { content: [{ type: 'text', text: 'ok' }] } },
        }] },
        { id: 'after', role: 'assistant', created: 4, content: [{ type: 'text', text: 'after' }] },
      ],
    });

    await useCommandCenter.getState().loadSessionMessages('sess-1', { retainMessageId: 'live-turn' });
    const messages = useCommandCenter.getState().chatMessages;
    expect(messages.map(m => m.id)).toEqual(['before', 'tool', 'after']);
    expect(messages.map(m => m.content)).toEqual(['before', '', 'after']);
    expect(messages[1].tool_calls?.[0]).toMatchObject({ id: 'tool-1', name: 'shell', result: 'ok', success: true });
    expect(messages.some(m => m.id === 'live-turn')).toBe(false);
    expect(messages[0].paceInitialVisibleChars).toBe('before'.length);
    expect(messages[2].paceInitialVisibleChars).toBe(0);
  });

  it('preserves the visible post-tool answer when Finish replaces the quiet work group', async () => {
    const narration = 'Checking 🔎';
    useCommandCenter.setState({
      chatMessages: [{
        id: 'live-turn', role: 'assistant', timestamp: new Date(0).toISOString(),
        content: narration + '\n\nResults', liveAnswerStart: narration.length + 2,
      }],
    });
    recordStreamVisibleContent('live-turn', 'Res');
    getSession.mockResolvedValueOnce({
      id: 'sess-1',
      conversation: [
        { id: 'step', role: 'assistant', created: 1, content: [{ type: 'text', text: narration }] },
        { id: 'answer', role: 'assistant', created: 2, content: [{ type: 'text', text: 'Results' }] },
      ],
    });

    await useCommandCenter.getState().loadSessionMessages('sess-1', { retainMessageId: 'live-turn' });
    const [step, answer] = useCommandCenter.getState().chatMessages;
    expect(step).toMatchObject({ id: 'step', content: narration });
    expect(answer).toMatchObject({ id: 'live-turn', content: 'Results', paceInitialVisibleChars: 3 });
  });

  it('reuses the live row id only for an exact authoritative text match', async () => {
    useCommandCenter.setState({
      chatMessages: [{ id: 'live-turn', role: 'assistant', content: 'complete answer', timestamp: new Date(2000).toISOString() }],
    });
    getSession.mockResolvedValueOnce({
      id: 'sess-1',
      conversation: [{ id: 'authoritative', role: 'assistant', created: 2, content: [{ type: 'text', text: 'complete answer' }] }],
    });
    await useCommandCenter.getState().loadSessionMessages('sess-1', { retainMessageId: 'live-turn' });
    expect(useCommandCenter.getState().chatMessages.map(m => m.id)).toEqual(['live-turn']);
    expect(useCommandCenter.getState().chatMessages[0].content).toBe('complete answer');
  });

  it('does not borrow an identical assistant row from an earlier turn when the current answer was corrected', async () => {
    useCommandCenter.setState({
      chatMessages: [{ id: 'live-turn', role: 'assistant', content: 'same short answer', timestamp: new Date(4000).toISOString() }],
    });
    getSession.mockResolvedValueOnce({
      id: 'sess-1',
      conversation: [
        { id: 'old-answer', role: 'assistant', created: 1, content: [{ type: 'text', text: 'same short answer' }] },
        { id: 'new-question', role: 'user', created: 2, content: [{ type: 'text', text: 'follow-up' }] },
        { id: 'current-answer', role: 'assistant', created: 3, content: [{ type: 'text', text: 'corrected current answer' }] },
      ],
    });
    await useCommandCenter.getState().loadSessionMessages('sess-1', { retainMessageId: 'live-turn' });
    const messages = useCommandCenter.getState().chatMessages;
    expect(messages.map(m => m.id)).toEqual(['old-answer', 'new-question', 'current-answer']);
    expect(messages[0].content).toBe('same short answer');
    expect(messages[2].content).toBe('corrected current answer');
  });
});
