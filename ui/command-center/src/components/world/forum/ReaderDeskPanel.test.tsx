/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
  readerIngest: vi.fn(), getBrainMemories: vi.fn(), brainMemoryExists: vi.fn(), askFromForum: vi.fn(), unregister: vi.fn(), registerDropZone: vi.fn(),
}));
vi.mock('../../../lib/api', () => ({ api: { getBrainMemories: mocks.getBrainMemories, brainMemoryExists: mocks.brainMemoryExists }, readerIngest: mocks.readerIngest }));
vi.mock('../../../lib/native-drag-drop', () => ({ registerDropZone: mocks.registerDropZone }));
vi.mock('./forumQuery', () => ({ askFromForum: mocks.askFromForum }));
import { ReaderDeskPanel, readerDocTitle, pickRecentRows } from './ReaderDeskPanel';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let root: Root, host: HTMLDivElement;
const flush = () => act(async () => { await Promise.resolve(); await Promise.resolve(); });
const digest = (over = {}) => ({ summary: 'Revenue grew 12%.', recall_query: 'q3 revenue grew', source: 'permagent.reader', token_count: 1200, char_count: 4800, is_visual: false, memory_key: 'reader:file:abc', already_ingested: false, ...over });
const mem = (over = {}) => ({ id: 'i1', key: 'reader:file:old', text: 'Annual plan\nBody text', description: null, ent: [], age: 0, weight: 1, timestamp: '2026-11-20T10:00:00Z', ...over });
const render = (props = {}) => { act(() => root.render(<ReaderDeskPanel agentName="The Reader" voice="Clear" onAsked={vi.fn()} {...props} />)); };
const input = () => host.querySelector('input[type=file]') as HTMLInputElement;
const pick = async (file: File) => {
  Object.defineProperty(input(), 'files', { value: [file], configurable: true });
  await act(async () => { input().dispatchEvent(new Event('change', { bubbles: true })); });
  await flush();
};
const click = (el: Element) => act(() => (el as HTMLElement).click());

beforeEach(() => {
  vi.clearAllMocks();
  mocks.registerDropZone.mockReturnValue(mocks.unregister);
  mocks.getBrainMemories.mockResolvedValue({ memories: [], total: 0, has_more: false });
  mocks.brainMemoryExists.mockResolvedValue(true);
  host = document.createElement('div'); document.body.append(host); root = createRoot(host);
});
afterEach(() => { act(() => root.unmount()); host.remove(); });

it('registers a bounded native drop zone and cleans it up on unmount', async () => {
  render(); await flush();
  const zone = mocks.registerDropZone.mock.calls[0][0];
  expect(zone.id).toBe('world-reader-desk-drop');
  expect(zone.getElement()).toBe(host.querySelector('.reader-desk-box'));
  expect(zone.priority).toBeGreaterThan(0);
  act(() => root.unmount());
  expect(mocks.unregister).toHaveBeenCalled();
  root = createRoot(host);
});

it('ingests a picked file and shows an honest digest', async () => {
  mocks.readerIngest.mockResolvedValue(digest());
  render(); await flush();
  const file = new File(['x'], 'q3.pdf', { type: 'application/pdf' });
  await pick(file);
  expect(mocks.readerIngest).toHaveBeenCalledWith(file, expect.objectContaining({ signal: expect.anything() }));
  const d = host.querySelector('[data-testid=reader-digest]')!.textContent!;
  expect(d).toContain('q3.pdf'); expect(d).toContain('Read as document text'); expect(d).toContain('4,800 characters');
  expect(d).toContain('1,200 tokens'); expect(d).toContain('Saved to your Brain'); expect(d).toContain('reader:file:abc'); expect(d).toContain('Summary: Revenue grew 12%.');
  expect(mocks.brainMemoryExists).toHaveBeenCalledWith('reader:file:abc', expect.anything());
  expect(host.querySelector('[role=status]')!.textContent).toContain('Saved q3.pdf');
  expect(host.textContent).toContain('Ask about this document');
});

it('says OCR for an image and flags an already-ingested file', async () => {
  mocks.readerIngest.mockResolvedValue(digest({ already_ingested: true }));
  render(); await flush();
  await pick(new File(['x'], 'shot.png', { type: 'image/png' }));
  const d = host.querySelector('[data-testid=reader-digest]')!.textContent!;
  expect(d).toContain('on-device OCR'); expect(d).toContain('Already in your Brain');
});

it('says plainly when nothing was stored for a picture', async () => {
  mocks.readerIngest.mockResolvedValue(digest({ is_visual: true, summary: '' }));
  const onOpenChat = vi.fn();
  render({ onOpenChat }); await flush();
  await pick(new File(['x'], 'photo.jpg', { type: 'image/jpeg' }));
  const d = host.querySelector('[data-testid=reader-digest]')!.textContent!;
  expect(d).toContain('nothing was added to your Brain'); expect(d).toContain('Chat');
  expect(host.textContent).not.toContain('Ask about this document');
  click([...host.querySelectorAll('button')].find(b => b.textContent?.includes('Open Chat'))!);
  expect(onOpenChat).toHaveBeenCalled();
});

it('shows the server refusal inline', async () => {
  mocks.readerIngest.mockRejectedValue(new Error("couldn't read this PDF cleanly — unreadable text"));
  render(); await flush();
  await pick(new File(['x'], 'bad.pdf', { type: 'application/pdf' }));
  expect(host.querySelector('.reader-desk-error')!.textContent).toContain("couldn't read this PDF cleanly");
  expect(host.querySelector('.reader-desk-live')!.textContent).toContain("couldn't read this PDF cleanly");
  expect(host.querySelector('[data-testid=reader-digest]')).toBeNull();
});

it('does not claim a save the Brain cannot confirm', async () => {
  mocks.readerIngest.mockResolvedValue(digest());
  mocks.brainMemoryExists.mockRejectedValue(new Error('memory not found'));
  render(); await flush();
  await pick(new File(['x'], 'q3.pdf', { type: 'application/pdf' }));
  const d = host.querySelector('[data-testid=reader-digest]')!.textContent!;
  expect(d).not.toContain('Saved to your Brain');
  expect(d).toContain("didn't confirm it was saved");
  expect(host.querySelector('.reader-desk-live')!.textContent).toContain('did not confirm');
});

it('announces when nothing was stored', async () => {
  mocks.readerIngest.mockResolvedValue(digest({ is_visual: true, summary: '' }));
  render(); await flush();
  await pick(new File(['x'], 'photo.jpg', { type: 'image/jpeg' }));
  expect(host.querySelector('.reader-desk-live')!.textContent).toContain('Nothing stored from photo.jpg');
});

it('routes a native drop through the registered handler', async () => {
  mocks.readerIngest.mockResolvedValue(digest());
  render(); await flush();
  const file = new File(['x'], 'native.pdf', { type: 'application/pdf' });
  const zone = mocks.registerDropZone.mock.calls[0][0];
  await act(async () => { await zone.onDrop(['/tmp/native.pdf'], async () => [file]); });
  await flush();
  expect(mocks.readerIngest).toHaveBeenCalledWith(file, expect.objectContaining({ signal: expect.anything() }));
});

it('ignores a second pick while a read is running and clears the status only once', async () => {
  let finish!: (d: unknown) => void;
  mocks.readerIngest.mockReturnValueOnce(new Promise(r => { finish = r; }));
  render(); await flush();
  await pick(new File(['x'], 'slow.pdf', { type: 'application/pdf' }));
  expect(host.querySelector('.reader-desk-live')!.textContent).toContain('Reading slow.pdf');
  expect(host.querySelector('.reader-desk-box')!.getAttribute('aria-disabled')).toBe('true');
  expect(host.querySelector('.reader-desk-box')!.textContent).toContain('Reading slow.pdf');
  expect(host.querySelector('.reader-desk-box')!.textContent).not.toContain('Drop a file here');
  const zone = mocks.registerDropZone.mock.calls[0][0];
  act(() => zone.onEnter());
  expect(host.querySelector('.reader-desk-box')!.textContent).not.toContain('Drop to read');
  await pick(new File(['y'], 'second.pdf', { type: 'application/pdf' }));
  expect(mocks.readerIngest).toHaveBeenCalledTimes(1);
  expect(host.querySelector('.reader-desk-live')!.textContent).toContain('Still reading slow.pdf');
  await act(async () => { finish(digest()); });
  await flush();
  expect(host.querySelector('.reader-desk-box')!.getAttribute('aria-disabled')).toBeNull();
  expect(host.querySelector('[data-testid=reader-digest]')!.textContent).toContain('slow.pdf');
});

it('does not steal the selection or the typed question when the user picked a row during a read', async () => {
  mocks.getBrainMemories.mockResolvedValue({ total: 1, has_more: false, memories: [mem({ id: 'b', key: 'reader:file:b', description: 'Board minutes', text: 'The board approved the budget.' })] });
  let finish!: (d: unknown) => void;
  mocks.readerIngest.mockReturnValueOnce(new Promise(r => { finish = r; }));
  render(); await flush();
  await pick(new File(['x'], 'slow.pdf', { type: 'application/pdf' }));
  click(host.querySelector('.reader-desk-list button')!);
  const q = host.querySelector('#reader-desk-question') as HTMLTextAreaElement;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(q, 'My own question');
    q.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(async () => { finish(digest()); });
  await flush();
  expect(host.querySelector('.reader-desk-ask b')!.textContent).toBe('Board minutes');
  expect((host.querySelector('#reader-desk-question') as HTMLTextAreaElement).value).toBe('My own question');
});

it('stops a read that never finishes, says so, and re-enables the box', async () => {
  vi.useFakeTimers();
  try {
    mocks.readerIngest.mockImplementationOnce((_f: File, opts?: { signal?: AbortSignal }) => new Promise((_r, reject) => {
      opts?.signal?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')));
    }));
    render(); await flush();
    await pick(new File(['x'], 'huge.pdf', { type: 'application/pdf' }));
    await act(async () => { await vi.advanceTimersByTimeAsync(120_000); });
    expect(host.querySelector('.reader-desk-error')!.textContent).toContain('longer than two minutes');
    expect(host.querySelector('.reader-desk-box')!.getAttribute('aria-disabled')).toBeNull();
  } finally { vi.useRealTimers(); }
});

it('does nothing after unmount when the save confirmation resolves late', async () => {
  mocks.readerIngest.mockResolvedValue(digest());
  let confirm!: (v: true) => void;
  mocks.brainMemoryExists.mockReturnValue(new Promise(r => { confirm = r; }));
  const errors = vi.spyOn(console, 'error').mockImplementation(() => {});
  render(); await flush();
  await pick(new File(['x'], 'q3.pdf', { type: 'application/pdf' }));
  act(() => root.unmount());
  await act(async () => { confirm(true); });
  await flush();
  expect(mocks.getBrainMemories).toHaveBeenCalledTimes(1);
  expect(errors).not.toHaveBeenCalled();
  errors.mockRestore();
  root = createRoot(host);
});

it('lists documents people gave the Reader before project re-index rows', () => {
  const rows = [{ key: 'doc:p:a.md' }, { key: 'reader:file:1' }, { key: 'doc:p:b.md' }, { key: 'reader:file:2' }];
  expect(pickRecentRows(rows).map(r => r.key)).toEqual(['reader:file:1', 'reader:file:2', 'doc:p:a.md', 'doc:p:b.md']);
  expect(pickRecentRows(rows, 2)).toHaveLength(2);
});

it('is keyboard operable and labelled', async () => {
  render(); await flush();
  const box = host.querySelector('.reader-desk-box') as HTMLElement;
  expect(box.getAttribute('aria-label')).toContain('Choose a document'); expect(box.tabIndex).toBe(0);
  const spy = vi.spyOn(input(), 'click');
  act(() => { box.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })); });
  expect(spy).toHaveBeenCalled();
});

it('accepts an HTML5 drop on the box', async () => {
  mocks.readerIngest.mockResolvedValue(digest());
  render(); await flush();
  const file = new File(['x'], 'dropped.txt', { type: 'text/plain' });
  const ev = new Event('drop', { bubbles: true, cancelable: true }) as Event & { dataTransfer?: unknown };
  ev.dataTransfer = { files: [file], types: ['Files'] };
  await act(async () => { host.querySelector('.reader-desk-box')!.dispatchEvent(ev); });
  await flush();
  expect(mocks.readerIngest).toHaveBeenCalledWith(file, expect.objectContaining({ signal: expect.anything() }));
});

it('lists recent Reader documents with human titles', async () => {
  mocks.getBrainMemories.mockResolvedValue({ total: 3, has_more: false, memories: [
    mem({ id: 'a', key: 'doc:proj:notes/Plan.md', text: 'x' }),
    mem({ id: 'b', key: 'reader:file:b', description: 'Board minutes', text: 'y' }),
    mem({ id: 'c', key: 'reader:file:c', text: '# Annual plan\nbody' }),
  ] });
  render(); await flush();
  expect(mocks.getBrainMemories).toHaveBeenCalledWith({ source: 'permagent.reader', limit: 30 });
  const rows = [...host.querySelectorAll('.reader-desk-list button')].map(b => b.textContent ?? '');
  expect(rows).toHaveLength(3);
  ['Board minutes', 'Annual plan', 'Plan.md'].forEach((title, i) => expect(rows[i].startsWith(title)).toBe(true));
  expect(host.textContent).not.toContain('reader:file:b');
  expect(rows[2]).toContain('Project document');
  expect(rows[0]).not.toContain('Project document');
  // The full title stays in the accessible name; the visual span truncates with an ellipsis in CSS.
  expect([...host.querySelectorAll('.reader-desk-list button')].map(b => b.textContent)).toEqual([expect.stringContaining('Board minutes'), expect.stringContaining('Annual plan'), expect.stringContaining('Plan.md')]);
});

it('derives titles without ever showing a raw sha', () => {
  expect(readerDocTitle({ key: 'reader:file:deadbeef', text: '', description: null })).toBe('Untitled document');
});

it('has honest empty and error states', async () => {
  render(); await flush();
  expect(host.textContent).toContain('No documents read yet');
  mocks.getBrainMemories.mockRejectedValueOnce(new Error('connection refused'));
  act(() => root.unmount()); root = createRoot(host);
  render(); await flush();
  expect(host.querySelector('[role=alert]')!.textContent).toContain('connection refused');
  click([...host.querySelectorAll('button')].find(b => b.textContent === 'Try again')!);
  await flush();
  expect(host.textContent).toContain('No documents read yet');
});

it('asks about a selected recent document with grounded context and an editable question', async () => {
  mocks.getBrainMemories.mockResolvedValue({ total: 1, has_more: false, memories: [mem({ id: 'b', key: 'reader:file:b', description: 'Board minutes', text: 'The board approved the budget.' })] });
  mocks.askFromForum.mockResolvedValue(undefined);
  const onAsked = vi.fn();
  render({ onAsked }); await flush();
  click(host.querySelector('.reader-desk-list button')!);
  expect(host.textContent).toContain('The board approved the budget.');
  expect(host.textContent).toContain('follow-ups continue it');
  expect(host.textContent).not.toContain('This starts a new conversation');
  const q = host.querySelector('#reader-desk-question') as HTMLTextAreaElement;
  expect(q.value).toBe('Explain the key claim, supporting evidence and unresolved questions of "Board minutes".');
  await act(async () => {
    const set = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
    set.call(q, 'What was approved?'); q.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(async () => { click([...host.querySelectorAll('button')].find(b => b.textContent?.includes('Ask about this document'))!); });
  await flush();
  expect(mocks.askFromForum).toHaveBeenCalledWith('What was approved?', 'The Reader', '', 'Clear', 'query', expect.objectContaining({ title: 'Board minutes', memoryKey: 'reader:file:b' }));
  expect(onAsked).toHaveBeenCalled();
});

it('asks about the just-ingested document using its recall query and summary', async () => {
  mocks.readerIngest.mockResolvedValue(digest());
  mocks.askFromForum.mockResolvedValue(undefined);
  render(); await flush();
  await pick(new File(['x'], 'q3.pdf', { type: 'application/pdf' }));
  await act(async () => { click([...host.querySelectorAll('button')].find(b => b.textContent?.includes('Ask about this document'))!); });
  expect(mocks.askFromForum.mock.calls[0][5]).toEqual({ title: 'q3.pdf', memoryKey: 'reader:file:abc', recallQuery: 'q3 revenue grew' });
});

it('shows a send failure and keeps the question', async () => {
  mocks.readerIngest.mockResolvedValue(digest());
  mocks.askFromForum.mockRejectedValue(new Error('Wait for the current reply, or stop it first.'));
  render(); await flush();
  await pick(new File(['x'], 'q3.pdf', { type: 'application/pdf' }));
  await act(async () => { click([...host.querySelectorAll('button')].find(b => b.textContent?.includes('Ask about this document'))!); });
  expect(host.querySelector('.reader-desk-ask [role=alert]')!.textContent).toContain('current reply');
});
