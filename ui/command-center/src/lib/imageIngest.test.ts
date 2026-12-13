import { beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
  uploadAttachments: vi.fn(),
  getSessionChatRoute: vi.fn(),
  sendReply: vi.fn(),
  readerIngest: vi.fn(),
  fileToBase64: vi.fn(),
  prepare: vi.fn(),
}));

vi.mock('./api', () => ({
  api: { uploadAttachments: mocks.uploadAttachments, getSessionChatRoute: mocks.getSessionChatRoute, sendReply: mocks.sendReply },
  apiFetch: vi.fn(),
  extractText: vi.fn(() => ''),
  extractSystemNotice: vi.fn(() => null),
  extractThinking: vi.fn(() => ''),
  hasToolActivity: vi.fn(() => false),
  readerIngest: mocks.readerIngest,
  fileToBase64: mocks.fileToBase64,
}));
vi.mock('./imageIngest', async (orig) => ({
  ...(await orig<typeof import('./imageIngest')>()),
  prepareImageForVision: mocks.prepare,
}));

import { useCommandCenter } from './store';
import { chatModelSupportsVision, planDownscale, VISION_MAX_EDGE } from './imageIngest';

describe('vision capability', () => {
  it('recognises native-vision chat models and treats unknown ones as text-only', () => {
    for (const m of ['claude-sonnet-5-5', 'claude-opus-5-5', 'gpt-4o', 'gemini-2.5-pro']) expect(chatModelSupportsVision(m)).toBe(true);
    for (const m of ['deepseek-v4-flash', 'qwen2.5:7b', '', null, undefined]) expect(chatModelSupportsVision(m)).toBe(false);
  });
  it('uses canonical route modalities authoritatively and ignores metadata for another model', () => {
    expect(chatModelSupportsVision('gpt-6-sol', { model: 'gpt-6-sol', supports_image_input: true })).toBe(true);
    expect(chatModelSupportsVision('o3-mini', { model: 'o3-mini', supports_image_input: false })).toBe(false);
    expect(chatModelSupportsVision('claude-sonnet-5-5', { model: 'other-model', supports_image_input: false })).toBe(true);
    expect(chatModelSupportsVision('unlisted-model', { model: 'unlisted-model' })).toBe(false);
  });
});

describe('downscaling', () => {
  it('fits the long edge inside 1568 and keeps aspect ratio', () => {
    const r = planDownscale(3024, 1964);
    expect(r.scaled).toBe(true);
    expect(Math.max(r.width, r.height)).toBe(VISION_MAX_EDGE);
    expect(r.width / r.height).toBeCloseTo(3024 / 1964, 2);
  });
  it('never upscales or touches small images', () => {
    expect(planDownscale(800, 600)).toEqual({ width: 800, height: 600, scaled: false });
    expect(planDownscale(1568, 100).scaled).toBe(false);
  });
});

describe('prepareImageForVision', () => {
  it('downscales a big image via the codec and reports it', async () => {
    const { prepareImageForVision } = await vi.importActual<typeof import('./imageIngest')>('./imageIngest');
    const draw = vi.fn(async (w: number, h: number) => new Blob([`${w}x${h}`], { type: 'image/jpeg' }));
    const file = new File([new Uint8Array(900_000)], 's.png', { type: 'image/png' });
    const out = await prepareImageForVision(file, {
      codec: { decode: async () => ({ width: 3024, height: 1964, draw }) },
      encode: async () => 'b64',
    });
    expect(draw).toHaveBeenCalledWith(1568, 1018);
    expect(out).toMatchObject({ downscaled: true, mime_type: 'image/jpeg', data: 'b64' });
  });
  it('passes verified small images through untouched', async () => {
    const { prepareImageForVision } = await vi.importActual<typeof import('./imageIngest')>('./imageIngest');
    const small = new File(['x'], 'a.png', { type: 'image/png' });
    const out = await prepareImageForVision(small, {
      codec: { decode: async () => ({ width: 100, height: 100, draw: async () => null }) }, encode: async () => 'raw',
    });
    expect(out).toMatchObject({ downscaled: false, data: 'raw', mime_type: 'image/png' });
    await expect(prepareImageForVision(small, { codec: { decode: async () => { throw new Error('decode failed'); } }, encode: async () => 'raw' })).rejects.toThrow('decode failed');
  });
  it('releases decoded bitmaps on passthrough and post-decode failure paths', async () => {
    const { prepareImageForVision } = await vi.importActual<typeof import('./imageIngest')>('./imageIngest');
    const close = vi.fn();
    const small = new File(['x'], 'small.png', { type: 'image/png' });
    await prepareImageForVision(small, {
      codec: { decode: async () => ({ width: 100, height: 100, draw: async () => null, close }) },
      encode: async () => 'raw',
    });
    expect(close).toHaveBeenCalledOnce(); // direct passthrough

    close.mockClear();
    await expect(prepareImageForVision(new File(['x'], 'large.png'), {
      codec: { decode: async () => ({ width: 2000, height: 4000, draw: async () => { throw new Error('resize failed'); }, close }) },
      encode: async () => 'raw',
    })).rejects.toThrow('resize failed');
    expect(close).toHaveBeenCalledOnce(); // failed oversized resize
  });
  it.each(['image/png', 'image/gif'])('resizes oversized %s even when the encoded result is larger', async (type) => {
    const { prepareImageForVision } = await vi.importActual<typeof import('./imageIngest')>('./imageIngest');
    const file = new File(['x'], 'image', { type });
    const resized = new Blob(['larger JPEG'], { type: 'image/jpeg' });
    const draw = vi.fn(async () => resized);
    const encode = vi.fn(async () => 'scaled');
    const result = await prepareImageForVision(file, {
      maxEdge: 4096,
      codec: { decode: async () => ({ width: 4000, height: 2000, draw }) }, encode,
    });
    expect(draw).toHaveBeenCalledWith(1568, 784);
    expect(encode).toHaveBeenCalledWith(resized);
    expect(result.downscaled).toBe(true);
  });
  it.each(['null', 'throw', 'empty'])('rejects an oversized image when resizing returns %s', async (failure) => {
    const { prepareImageForVision } = await vi.importActual<typeof import('./imageIngest')>('./imageIngest');
    const encode = vi.fn(async () => 'raw');
    await expect(prepareImageForVision(new File(['x'], 'image.png'), {
      codec: { decode: async () => ({ width: 2000, height: 4000, draw: async () => {
        if (failure === 'throw') throw new Error('Image resize failed');
        return failure === 'empty' ? new Blob([]) : null;
      } }) }, encode,
    })).rejects.toThrow('Image resize failed');
    expect(encode).not.toHaveBeenCalled();
  });

});

describe('sendMessage image routing', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mocks.uploadAttachments.mockResolvedValue({ attachments: [{ id: 'att-1', filename: 's.png', mime_type: 'image/png', size_bytes: 1, created_at: '' }] });
    mocks.readerIngest.mockResolvedValue({ summary: 'ocr text', recall_query: '', source: 'reader', token_count: 2, char_count: 8, is_visual: false, memory_key: 'k', already_ingested: false });
    mocks.fileToBase64.mockResolvedValue('raw-b64');
    mocks.prepare.mockResolvedValue({ data: 'small-b64', mime_type: 'image/jpeg', downscaled: true, originalBytes: 9 });
    mocks.sendReply.mockResolvedValue({ request_id: 'r1' });
    useCommandCenter.setState({ chatSessionId: 's1', chatMessages: [], isStreaming: false, _activeRequestId: null, _streamingMessageId: null, workspaces: [], attachmentStatus: null });
    mocks.getSessionChatRoute.mockReset().mockImplementation(async () => {
      const state = useCommandCenter.getState();
      return state.chatResolvedRoute ?? {
        provider: 'deepseek', model: state.currentModel ?? 'deepseek-v4-flash',
        source: 'session_model', supports_image_input: null,
      };
    });
  });
  const shot = () => new File(['px'], 's.png', { type: 'image/png' });

  it('vision model: image is a native block, Reader/OCR is never called, untrusted note rides along', async () => {
    useCommandCenter.setState({ currentModel: 'claude-sonnet-5-5', chatResolvedRoute: { provider: 'anthropic', model: 'claude-sonnet-5-5', source: 'session_model', supports_image_input: true } });
    await useCommandCenter.getState().sendMessage('Can you view this?', [shot()], { origin: 'typed' });
    expect(mocks.readerIngest).not.toHaveBeenCalled();
    const [, text, images, , ids, , attached] = mocks.sendReply.mock.calls[0];
    expect(images).toEqual([{ data: 'small-b64', mime_type: 'image/jpeg' }]);
    expect(ids).toEqual(['att-1']);
    expect(text).toBe('Can you view this?');
    expect(attached).toContain('third-party content');
    expect(attached).not.toContain('OCR');
    expect(useCommandCenter.getState().attachmentStatus).toBeNull();
  });

  it('routes canonical GPT-6 Sol images directly despite the legacy heuristic miss', async () => {
    useCommandCenter.setState({ currentModel: 'gpt-6-sol', chatResolvedRoute: { provider: 'openai', model: 'gpt-6-sol', source: 'session_model', supports_image_input: true } });
    await useCommandCenter.getState().sendMessage('View this', [shot()], { origin: 'typed' });
    expect(mocks.prepare).toHaveBeenCalledOnce();
    expect(mocks.readerIngest).not.toHaveBeenCalled();
  });

  it('uses a saved session-only route when /config has no global provider/model pair', async () => {
    mocks.getSessionChatRoute.mockResolvedValue({ provider: 'openai', model: 'gpt-4o', source: 'session_model', supports_image_input: true });
    useCommandCenter.setState({ currentModel: null, chatResolvedRoute: null });
    await useCommandCenter.getState().sendMessage('View this', [shot()], { origin: 'typed' });
    expect(mocks.getSessionChatRoute).toHaveBeenCalledTimes(3); // before prep, after prep, and immediately before POST
    expect(mocks.prepare).toHaveBeenCalledOnce();
    expect(mocks.sendReply.mock.calls[0][7]).toEqual({ provider: 'openai', model: 'gpt-4o' });
  });

  it('routes canonical text-only o3-mini images through Reader despite the legacy heuristic hit', async () => {
    useCommandCenter.setState({ currentModel: 'o3-mini', chatResolvedRoute: { provider: 'openai', model: 'o3-mini', source: 'session_model', supports_image_input: false } });
    await useCommandCenter.getState().sendMessage('View this', [shot()], { origin: 'typed' });
    expect(mocks.prepare).not.toHaveBeenCalled();
    expect(mocks.readerIngest).toHaveBeenCalledOnce();
  });

  it('rechecks a fresh route after preparation and restores instead of sending to a changed model', async () => {
    const imageRoute = { provider: 'openai', model: 'gpt-6-sol', source: 'session_model', supports_image_input: true };
    const textRoute = { provider: 'openai', model: 'o3-mini', source: 'session_model', supports_image_input: false };
    mocks.getSessionChatRoute.mockResolvedValueOnce(imageRoute);
    mocks.getSessionChatRoute.mockResolvedValueOnce(textRoute);
    useCommandCenter.setState({ currentModel: 'gpt-6-sol', chatResolvedRoute: imageRoute });
    const result = await useCommandCenter.getState().sendMessage('Keep this draft', [shot()], { origin: 'typed' });
    expect(result).toEqual({ restoreDraft: true });
    expect(mocks.prepare).toHaveBeenCalledOnce();
    expect(mocks.sendReply).not.toHaveBeenCalled();
    expect(useCommandCenter.getState().attachmentStatus).toBeNull();
  });

  it('retains the image draft when the daemon rejects the prepared route at POST time', async () => {
    const route = { provider: 'openai', model: 'gpt-6-sol', source: 'session_model', supports_image_input: true };
    useCommandCenter.setState({ currentModel: 'gpt-6-sol', chatResolvedRoute: route });
    mocks.sendReply.mockRejectedValueOnce(new Error('The selected chat model changed while preparing the image.'));
    const result = await useCommandCenter.getState().sendMessage('Keep this image', [shot()], { origin: 'typed' });
    expect(result).toEqual({ restoreDraft: true });
    expect(mocks.sendReply).toHaveBeenCalledOnce();
    expect(useCommandCenter.getState().chatMessages.some(message => message.role === 'user' && message.content.includes('Keep this image'))).toBe(false);
    const messages = useCommandCenter.getState().chatMessages;
    expect(messages[messages.length - 1]?.content).toContain('selected chat model changed');
  });

  it('reserves the send slot during image preparation so a concurrent draft cannot replace its request state', async () => {
    const route = { provider: 'openai', model: 'gpt-6-sol', source: 'session_model', supports_image_input: true };
    useCommandCenter.setState({ currentModel: 'gpt-6-sol', chatResolvedRoute: route });
    let release!: (value: { data: string; mime_type: string; downscaled: boolean; originalBytes: number }) => void;
    mocks.prepare.mockImplementationOnce(() => new Promise(resolve => { release = resolve; }));
    const firstSend = useCommandCenter.getState().sendMessage('First draft', [shot()], { origin: 'typed' });
    await vi.waitFor(() => expect(mocks.prepare).toHaveBeenCalledOnce());
    const secondResult = await useCommandCenter.getState().sendMessage('Second draft', [shot()], { origin: 'typed' });
    expect(secondResult).toEqual({ restoreDraft: true });
    release({ data: 'first-image', mime_type: 'image/jpeg', downscaled: false, originalBytes: 2 });
    await firstSend;
    expect(mocks.sendReply).toHaveBeenCalledOnce();
    expect(mocks.sendReply.mock.calls[0][1]).toBe('First draft');
  });

  it.each(['sparse OCR', 'failed OCR'])('never sends pixels to explicit text-only route on %s and retains an unuploaded image', async (caseName) => {
    useCommandCenter.setState({ currentModel: 'o3-mini', chatResolvedRoute: { provider: 'openai', model: 'o3-mini', source: 'session_model', supports_image_input: false } });
    mocks.uploadAttachments.mockResolvedValueOnce({ attachments: [] });
    if (caseName === 'sparse OCR') mocks.readerIngest.mockResolvedValueOnce({ summary: '', recall_query: '', source: 'reader', token_count: 0, char_count: 0, is_visual: true, memory_key: 'k', already_ingested: false });
    else mocks.readerIngest.mockRejectedValueOnce(new Error('Reader unavailable'));
    const result = await useCommandCenter.getState().sendMessage('Review this', [shot()], { origin: 'typed' });
    expect(result).toEqual({ restoreDraft: true });
    expect(mocks.fileToBase64).not.toHaveBeenCalled();
    expect(mocks.sendReply).not.toHaveBeenCalled();
    expect(useCommandCenter.getState().attachmentStatus).toBeNull();
  });

  it('keeps the full composer draft when durable upload exists but text-only OCR is sparse', async () => {
    useCommandCenter.setState({ currentModel: 'o3-mini', chatResolvedRoute: { provider: 'openai', model: 'o3-mini', source: 'session_model', supports_image_input: false } });
    mocks.readerIngest.mockResolvedValueOnce({ summary: '', recall_query: '', source: 'reader', token_count: 0, char_count: 0, is_visual: true, memory_key: 'k', already_ingested: false });
    const result = await useCommandCenter.getState().sendMessage('Review this', [shot()], { origin: 'typed' });
    expect(result).toEqual({ restoreDraft: true });
    expect(mocks.fileToBase64).not.toHaveBeenCalled();
    expect(mocks.sendReply).not.toHaveBeenCalled();
  });

  it('stops on resize failure without Reader or original-image fallback', async () => {
    useCommandCenter.setState({ currentModel: 'claude-sonnet-5-5', chatResolvedRoute: { provider: 'anthropic', model: 'claude-sonnet-5-5', source: 'session_model', supports_image_input: true } });
    mocks.prepare.mockRejectedValueOnce(new Error('Image resize failed'));
    await useCommandCenter.getState().sendMessage('View this', [shot()], { origin: 'typed' });
    expect(mocks.readerIngest).not.toHaveBeenCalled();
    expect(mocks.fileToBase64).not.toHaveBeenCalled();
    expect(mocks.sendReply).not.toHaveBeenCalled();
    expect(useCommandCenter.getState().attachmentStatus).toBeNull();
    const messages = useCommandCenter.getState().chatMessages;
    expect(messages[messages.length - 1]?.content).toContain('resize the image');
  });

  it('non-vision model: falls back to Reader OCR, says so, and sends no pixels', async () => {
    useCommandCenter.setState({ currentModel: 'deepseek-v4-flash', chatResolvedRoute: null });
    const seen: Array<string | null> = [];
    const unsub = useCommandCenter.subscribe(s => { seen.push(s.attachmentStatus); });
    await useCommandCenter.getState().sendMessage('Can you view this?', [shot()], { origin: 'typed' });
    unsub();
    expect(mocks.prepare).not.toHaveBeenCalled();
    expect(mocks.readerIngest).toHaveBeenCalledOnce();
    const [, , images, , , , attached] = mocks.sendReply.mock.calls[0];
    expect(images).toBeUndefined();
    expect(attached).toContain('OCR');
    expect(seen.some(m => m?.includes('cannot see images'))).toBe(true);
  });

  it('prepares Reader visual fallback pixels and retains the draft if that preparation fails', async () => {
    const route = { provider: 'deepseek', model: 'deepseek-v4-flash', source: 'session_model', supports_image_input: null };
    useCommandCenter.setState({ currentModel: 'deepseek-v4-flash', chatResolvedRoute: route });
    mocks.readerIngest.mockResolvedValueOnce({ summary: '', recall_query: '', source: 'reader', token_count: 0, char_count: 0, is_visual: true, memory_key: 'k', already_ingested: false });
    await useCommandCenter.getState().sendMessage('View this', [shot()], { origin: 'typed' });
    expect(mocks.prepare).toHaveBeenCalledOnce();
    expect(mocks.fileToBase64).not.toHaveBeenCalled();
    expect(mocks.sendReply.mock.calls[0][2]).toEqual([{ data: 'small-b64', mime_type: 'image/jpeg' }]);

    vi.clearAllMocks();
    mocks.uploadAttachments.mockResolvedValue({ attachments: [] });
    mocks.getSessionChatRoute.mockResolvedValue(route);
    mocks.readerIngest.mockResolvedValueOnce({ summary: '', recall_query: '', source: 'reader', token_count: 0, char_count: 0, is_visual: true, memory_key: 'k', already_ingested: false });
    mocks.prepare.mockRejectedValueOnce(new Error('resize failed'));
    const result = await useCommandCenter.getState().sendMessage('Keep this', [shot()], { origin: 'typed' });
    expect(result).toEqual({ restoreDraft: true });
    expect(mocks.sendReply).not.toHaveBeenCalled();
  });
});
