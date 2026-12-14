/**
 * Row 7 of the 2026-11-17 unwired-features audit: the chat kept only the TEXT
 * of a tool result. An MCP `image` part was dropped on the way into the store,
 * and an image-only result fell back to `JSON.stringify(value)` — copying the
 * whole base64 into the card's `result` string. These pin the store half of the
 * fix on both paths that build tool cards: history reload and the Finish
 * rehydrate that lights cards up at the end of a live turn.
 *
 * The conversation is the real wire shape (tool_result_serde wrapper, rmcp
 * camelCase content with `annotations.audience` and `_meta`).
 */
import { beforeEach, describe, expect, it, vi } from 'vitest';

const { getSession } = vi.hoisted(() => ({ getSession: vi.fn() }));

vi.mock('./api', async (importOriginal) => {
  const actual = await importOriginal<typeof import('./api')>();
  return { ...actual, api: { ...actual.api, getSession } };
});

import { MAX_INLINE_TOOL_IMAGE_CHARS, TOOL_IMAGE_ATTACHMENT_META, useCommandCenter } from './store';
import type { DaemonMessage } from './api';

const meta = { userVisible: true, agentVisible: true };
const PNG = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==';

function conversationWith(resultContent: unknown[]): DaemonMessage[] {
  return [
    {
      id: 'u1', role: 'user', created: 1_790_000_000, metadata: meta,
      content: [{ type: 'text', text: 'Make a poster of a lighthouse at dusk.' }],
    },
    {
      id: 'a1', role: 'assistant', created: 1_790_000_010, metadata: meta,
      content: [
        { type: 'text', text: 'Generating it now.' },
        {
          type: 'toolRequest', id: 'toolu_img',
          toolCall: { status: 'success', value: { name: 'generate_image', arguments: { prompt: 'lighthouse' } } },
        },
      ],
    },
    {
      id: 'u2', role: 'user', created: 1_790_000_011, metadata: meta,
      content: [{
        type: 'toolResponse', id: 'toolu_img',
        toolResult: { status: 'success', value: { content: resultContent, isError: false } },
      }],
    },
    {
      id: 'a2', role: 'assistant', created: 1_790_000_020, metadata: meta,
      content: [{ type: 'text', text: 'Here is your poster.' }],
    },
  ];
}

async function loadCard(resultContent: unknown[]) {
  getSession.mockResolvedValueOnce({ id: 'sess-1', conversation: conversationWith(resultContent) });
  await useCommandCenter.getState().loadSessionMessages('sess-1');
  return useCommandCenter.getState().chatMessages.find(m => m.id === 'a1')?.tool_calls?.[0];
}

describe('tool-result images in the store', () => {
  beforeEach(() => {
    getSession.mockReset();
    useCommandCenter.setState({
      chatMessages: [], chatSessionId: 'sess-1', sessionLoadError: null,
      isStreaming: false, _streamingMessageId: null, _activeRequestId: null,
    });
  });

  it('keeps a user-audience image on the card next to the text', async () => {
    const card = await loadCard([
      { type: 'text', text: 'Saved poster.png (1024x1024, ~$0.04).' },
      { type: 'image', data: PNG, mimeType: 'image/png', annotations: { audience: ['user'] } },
    ]);
    expect(card).toMatchObject({ name: 'generate_image', result: 'Saved poster.png (1024x1024, ~$0.04).', success: true });
    expect(card?.images).toEqual([{ mimeType: 'image/png', data: PNG }]);
  });

  it('drops an image addressed to the model only', async () => {
    const card = await loadCard([
      { type: 'text', text: 'done' },
      { type: 'image', data: PNG, mimeType: 'image/png', annotations: { audience: ['assistant'] } },
    ]);
    expect(card?.images).toBeUndefined();
  });

  it('references a saved attachment instead of holding the base64 a second time', async () => {
    const card = await loadCard([
      { type: 'text', text: 'Saved.' },
      {
        type: 'image', data: PNG, mimeType: 'image/png', annotations: { audience: ['user'] },
        _meta: { [TOOL_IMAGE_ATTACHMENT_META]: { session_id: 'sess-1', attachment_id: 'att-9' } },
      },
    ]);
    expect(card?.images).toEqual([
      { mimeType: 'image/png', attachment: { sessionId: 'sess-1', attachmentId: 'att-9' } },
    ]);
    expect(JSON.stringify(card)).not.toContain(PNG);
  });

  it('never copies base64 into the result string of an image-only result', async () => {
    const big = 'A'.repeat(4096);
    const card = await loadCard([{ type: 'image', data: big, mimeType: 'image/png' }]);
    expect(card?.images).toEqual([{ mimeType: 'image/png', data: big }]);
    expect(card?.result).not.toContain(big);
    expect(card?.result).toContain('4096 base64 chars omitted');
  });

  it('marks an oversized inline image instead of keeping it, and ignores non-image MIME types', async () => {
    const huge = 'A'.repeat(MAX_INLINE_TOOL_IMAGE_CHARS + 1);
    const card = await loadCard([
      { type: 'image', data: huge, mimeType: 'image/png' },
      { type: 'image', data: 'PGh0bWw+', mimeType: 'text/html' },
      { type: 'image', data: 'PHN2Zy8+', mimeType: 'image/svg+xml' },
    ]);
    expect(card?.images).toEqual([{ mimeType: 'image/png', tooLarge: true }]);
  });

  it('shows a tool that reported isError as failed, not as a pass', async () => {
    getSession.mockResolvedValueOnce({
      id: 'sess-1',
      conversation: conversationWith([]).map(m => m.id !== 'u2' ? m : {
        ...m,
        content: [{
          type: 'toolResponse', id: 'toolu_img',
          toolResult: {
            status: 'success',
            value: { content: [{ type: 'text', text: 'NOT GENERATED — over the ceiling.' }], isError: true },
          },
        }],
      }),
    });
    await useCommandCenter.getState().loadSessionMessages('sess-1');
    const card = useCommandCenter.getState().chatMessages.find(m => m.id === 'a1')?.tool_calls?.[0];
    expect(card).toMatchObject({ result: 'NOT GENERATED — over the ceiling.', success: false });
  });

  it('lights the image up on the Finish rehydrate at the end of a live turn', async () => {
    getSession.mockResolvedValue({
      id: 'sess-1',
      conversation: conversationWith([
        { type: 'text', text: 'Saved.' },
        { type: 'image', data: PNG, mimeType: 'image/png', annotations: { audience: ['user'] } },
      ]),
    });
    useCommandCenter.setState({
      chatMessages: [{ id: 'live-1', role: 'assistant', content: 'Generating it now.', timestamp: new Date(0).toISOString() }],
      _streamingMessageId: 'live-1',
      loadProposals: vi.fn(),
      loadSkills: vi.fn(),
    });
    useCommandCenter.getState().handleSessionEvent({ type: 'Finish', reason: 'stop' } as never);
    await vi.waitFor(() => {
      const card = useCommandCenter.getState().chatMessages
        .flatMap(m => m.tool_calls ?? [])
        .find(c => c.name === 'generate_image');
      expect(card?.images).toEqual([{ mimeType: 'image/png', data: PNG }]);
    });
  });
});
