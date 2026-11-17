/** @vitest-environment jsdom
 *
 * Row 7 of the 2026-11-17 unwired-features audit: a tool's image result must
 * be visible on its card — without expanding the card — open in the shared
 * Lightbox, and, when the daemon saved it as an attachment, load through the
 * authed attachment route (an `<img src>` pointed at that route would 401).
 */
import { act } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const { fetchAttachmentBlob } = vi.hoisted(() => ({ fetchAttachmentBlob: vi.fn() }));

vi.mock('../../lib/api', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../lib/api')>();
  return { ...actual, api: { ...actual.api, fetchAttachmentBlob } };
});

import { ToolResult } from './ToolResult';
import type { ToolCall } from '../../lib/store';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const PNG = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==';

let container: HTMLDivElement;
let root: Root;
const createObjectURL = vi.fn(() => 'blob:attachment-1');
const revokeObjectURL = vi.fn();

beforeEach(() => {
  fetchAttachmentBlob.mockReset();
  createObjectURL.mockClear();
  revokeObjectURL.mockClear();
  Object.assign(URL, { createObjectURL, revokeObjectURL });
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

function render(call: ToolCall) {
  act(() => { root.render(<ToolResult call={call} />); });
}

const flush = () => act(async () => { await Promise.resolve(); await Promise.resolve(); });

describe('ToolResult images', () => {
  it('shows an inline image on the collapsed card and opens it in the Lightbox', () => {
    render({
      name: 'generate_image', arguments: { prompt: 'lighthouse' }, result: 'Saved.', success: true,
      images: [{ mimeType: 'image/png', data: PNG }],
    });
    const toggle = container.querySelector('button[aria-expanded]') as HTMLButtonElement;
    expect(toggle.getAttribute('aria-expanded')).toBe('false');
    const img = container.querySelector('img') as HTMLImageElement;
    expect(img).not.toBeNull();
    expect(img.getAttribute('src')).toBe(`data:image/png;base64,${PNG}`);

    act(() => { img.click(); });
    expect(document.body.querySelector('[aria-label="Close image viewer"]')).not.toBeNull();
  });

  it('loads an attachment-backed image through the authed route as an object URL', async () => {
    fetchAttachmentBlob.mockResolvedValue(new Blob(['png-bytes'], { type: 'image/png' }));
    render({
      name: 'generate_image', arguments: {}, result: 'Saved.', success: true,
      images: [{ mimeType: 'image/png', attachment: { sessionId: 'sess-1', attachmentId: 'att-9' } }],
    });
    expect(container.textContent).toContain('Loading image');
    await flush();
    expect(fetchAttachmentBlob).toHaveBeenCalledWith('sess-1', 'att-9');
    const img = container.querySelector('img') as HTMLImageElement;
    expect(img.getAttribute('src')).toBe('blob:attachment-1');

    act(() => root.unmount());
    expect(revokeObjectURL).toHaveBeenCalledWith('blob:attachment-1');
    root = createRoot(container);
  });

  it('says so when the attachment cannot be fetched, and when an image was too large to keep', async () => {
    fetchAttachmentBlob.mockRejectedValue(new Error('HTTP 404'));
    render({
      name: 'generate_image', arguments: {}, result: 'Saved.', success: true,
      images: [
        { mimeType: 'image/png', attachment: { sessionId: 'sess-1', attachmentId: 'gone' } },
        { mimeType: 'image/png', tooLarge: true },
      ],
    });
    await flush();
    expect(container.querySelector('img')).toBeNull();
    expect(container.textContent).toContain('Image unavailable');
    expect(container.textContent).toContain('Image too large to show here');
  });

  it('refuses to show an attachment the route served as SVG', async () => {
    fetchAttachmentBlob.mockResolvedValue(new Blob(['<svg/>'], { type: 'image/svg+xml' }));
    render({
      name: 'generate_image', arguments: {}, result: 'Saved.', success: true,
      images: [{ mimeType: 'image/png', attachment: { sessionId: 'sess-1', attachmentId: 'att-svg' } }],
    });
    await flush();
    expect(container.querySelector('img')).toBeNull();
    expect(createObjectURL).not.toHaveBeenCalled();
    expect(container.textContent).toContain('Image unavailable');
  });

  it('switches to the new attachment without showing the revoked URL', async () => {
    fetchAttachmentBlob.mockResolvedValue(new Blob(['png-bytes'], { type: 'image/png' }));
    const call = (attachmentId: string): ToolCall => ({
      name: 'generate_image', arguments: {}, result: 'Saved.', success: true,
      images: [{ mimeType: 'image/png', attachment: { sessionId: 'sess-1', attachmentId } }],
    });
    render(call('att-1'));
    await flush();
    expect(container.querySelector('img')?.getAttribute('src')).toBe('blob:attachment-1');
    fetchAttachmentBlob.mockReturnValue(new Promise(() => {}));
    render(call('att-2'));
    await flush();
    expect(revokeObjectURL).toHaveBeenCalledWith('blob:attachment-1');
    expect(container.querySelector('img')).toBeNull();
    expect(container.textContent).toContain('Loading image');
  });

  it('renders no image strip for a text-only result', () => {
    render({ name: 'shell', arguments: {}, result: 'ok', success: true });
    expect(container.querySelector('img')).toBeNull();
  });
});
