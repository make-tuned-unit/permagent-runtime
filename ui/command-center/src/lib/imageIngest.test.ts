import { beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
  uploadAttachments: vi.fn(),
  sendReply: vi.fn(),
  readerIngest: vi.fn(),
  fileToBase64: vi.fn(),
  prepare: vi.fn(),
}));

vi.mock('./api', () => ({
  api: { uploadAttachments: mocks.uploadAttachments, sendReply: mocks.sendReply },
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
  });
  const shot = () => new File(['px'], 's.png', { type: 'image/png' });

  it('vision model: image is a native block, Reader/OCR is never called, untrusted note rides along', async () => {
    useCommandCenter.setState({ currentModel: 'claude-sonnet-5-5', chatResolvedRoute: null });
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

  it('stops on resize failure without Reader or original-image fallback', async () => {
    useCommandCenter.setState({ currentModel: 'claude-sonnet-5-5', chatResolvedRoute: null });
    mocks.prepare.mockRejectedValueOnce(new Error('Image resize failed'));
    await useCommandCenter.getState().sendMessage('View this', [shot()], { origin: 'typed' });
    expect(mocks.readerIngest).not.toHaveBeenCalled();
    expect(mocks.fileToBase64).not.toHaveBeenCalled();
    expect(mocks.sendReply).not.toHaveBeenCalled();
    expect(useCommandCenter.getState().attachmentStatus).toBeNull();
    expect(useCommandCenter.getState().chatMessages.at(-1)?.content).toContain('Please resize');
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
});
