/**
 * @vitest-environment jsdom
 *
 * NotesPanel meeting notes: markdown rendering (safely), the collapsed
 * transcript, editing (PUT, rollback, 404), and "Write again".
 */

import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

const { listProjectNotes, deleteProjectNote, updateProjectNote, regenerateMeeting, getMeetingTriage } = vi.hoisted(() => ({
  listProjectNotes: vi.fn(),
  deleteProjectNote: vi.fn(),
  updateProjectNote: vi.fn(),
  regenerateMeeting: vi.fn(),
  getMeetingTriage: vi.fn(),
}));

vi.mock('../../lib/api', () => ({
  api: { listProjectNotes, deleteProjectNote, updateProjectNote, regenerateMeeting, getMeetingTriage },
  apiFetch: vi.fn(),
  getApiBaseUrl: vi.fn(() => 'http://localhost:1234'),
}));

import { NotesPanel } from './NotesPanel';
import { useCommandCenter } from '../../lib/store';
import type { Project, ProjectNote } from './types';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const project = { id: 'p1', name: 'Proj' } as Project;

const MEETING_BODY = [
  '## Decisions',
  '',
  'We will **ship** on Friday.',
  '',
  '_Summary by `local/qwen`. Written on this Mac._',
  '',
  '## Your notes',
  '',
  'ask about pricing',
  '',
  '## Transcript',
  '',
  'ZZTRANSCRIPTZZ said hello',
].join('\n');

const meeting: ProjectNote = {
  id: 'm1', project_id: 'p1', title: 'Weekly sync', body: MEETING_BODY, memory_key: null,
  created_at: '2026-08-10T12:00:00Z', updated_at: '2026-08-10T12:00:00Z', recording_id: 'rec-1',
};
const plain: ProjectNote = {
  id: 'n1', project_id: 'p1', title: 'Plain', body: '## Heading\n\nSome *words*', memory_key: null,
  created_at: '2026-08-10T12:00:00Z', updated_at: '2026-08-10T12:00:00Z',
};

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  listProjectNotes.mockReset().mockResolvedValue([meeting, plain]);
  deleteProjectNote.mockReset();
  updateProjectNote.mockReset().mockResolvedValue(undefined);
  regenerateMeeting.mockReset().mockResolvedValue(undefined);
  getMeetingTriage.mockReset().mockResolvedValue({ status: 'completed' });
  useCommandCenter.setState({ projectsRev: 0 });
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.restoreAllMocks();
  vi.useRealTimers();
});

async function render() {
  await act(async () => root.render(<NotesPanel project={project} />));
}
async function open(title: string) {
  const row = Array.from(container.querySelectorAll<HTMLElement>('button[aria-expanded]'))
    .find(el => el.textContent?.includes(title))!;
  await act(async () => { row.click(); });
}
const q = (sel: string) => container.querySelector<HTMLElement>(sel);
const byText = (text: string) =>
  Array.from(container.querySelectorAll<HTMLElement>('button')).find(b => b.textContent?.trim() === text);
async function type(el: HTMLElement, value: string) {
  const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  const setter = Object.getOwnPropertyDescriptor(proto, 'value')!.set!;
  await act(async () => { setter.call(el, value); el.dispatchEvent(new Event('input', { bubbles: true })); });
}
async function click(el: HTMLElement | null | undefined) {
  if (!el) throw new Error('missing element');
  await act(async () => { el.click(); });
}

describe('markdown rendering', () => {
  it('renders a plain note as markdown', async () => {
    await render();
    await open('Plain');
    expect(q('h2')?.textContent).toBe('Heading');
    expect(container.textContent).not.toContain('##');
    expect(q('em')?.textContent).toBe('words');
    expect(byText('Write again')).toBeUndefined();
  });

  it('renders a meeting summary, a provenance caption and the user notes; transcript stays collapsed', async () => {
    await render();
    await open('Weekly sync');
    expect(q('h2')?.textContent).toBe('Decisions');
    expect(q('strong')?.textContent).toBe('ship');
    expect(container.textContent).not.toContain('**');
    expect(container.textContent).toContain('Summary by local/qwen. Written on this Mac.');
    expect(q('em')).toBeNull(); // provenance is a caption, not body text
    const mine = q('section[aria-label="Your notes"]')!;
    expect(mine.textContent).toContain('written by you');
    expect(mine.textContent).toContain('ask about pricing');
    expect(container.textContent).not.toContain('ZZTRANSCRIPTZZ');
    expect(q('[aria-label="Transcript"]')).toBeNull();

    await click(byText('Show transcript'));
    expect(q('[aria-label="Transcript"]')?.textContent).toContain('ZZTRANSCRIPTZZ said hello');
    await click(byText('Hide transcript'));
    expect(container.textContent).not.toContain('ZZTRANSCRIPTZZ');
  });

  it('does not execute or inject HTML from a note body', async () => {
    const hostile: ProjectNote = {
      ...plain, id: 'h1', title: 'Hostile',
      body: '<script>window.__pwned = 1</script><img src=x onerror="window.__pwned = 2"><b>raw</b>\n\n[x](javascript:alert(1))',
    };
    listProjectNotes.mockResolvedValue([hostile]);
    await render();
    await open('Hostile');
    expect(container.querySelector('script')).toBeNull();
    expect(container.querySelector('img')).toBeNull();
    expect(container.querySelector('b')).toBeNull();
    expect(container.textContent).toContain('<script>');
    expect((window as unknown as Record<string, unknown>).__pwned).toBeUndefined();
    const a = container.querySelector('a');
    expect(a?.getAttribute('href') ?? '').not.toMatch(/^javascript:/i);
  });
});

describe('editing', () => {
  it('PUTs the raw markdown and updates the view optimistically', async () => {
    await render();
    await open('Plain');
    await click(Array.from(container.querySelectorAll<HTMLElement>('[aria-label="Edit note"]'))[1]);
    const ta = q('textarea[aria-label="Edit note content"]') as HTMLTextAreaElement;
    expect(ta.value).toBe(plain.body);
    await type(ta, '## Changed\n\nnew text');
    await click(byText('Save changes'));
    expect(updateProjectNote).toHaveBeenCalledWith('p1', 'n1', '## Changed\n\nnew text');
    expect(q('textarea[aria-label="Edit note content"]')).toBeNull();
    expect(q('h2')?.textContent).toBe('Changed');
  });

  it('rolls back and keeps the draft when the save fails', async () => {
    updateProjectNote.mockRejectedValue(Object.assign(new Error('boom'), { status: 500 }));
    await render();
    await open('Plain');
    await click(Array.from(container.querySelectorAll<HTMLElement>('[aria-label="Edit note"]'))[1]);
    await type(q('textarea[aria-label="Edit note content"]')!, 'lost?');
    await click(byText('Save changes'));
    expect((q('textarea[aria-label="Edit note content"]') as HTMLTextAreaElement).value).toBe('lost?');
    expect(q('[role="alert"]')?.textContent).toContain("Couldn't save changes: boom");
    vi.spyOn(window, 'confirm').mockReturnValue(true);
    await click(byText('Cancel')); // dirty -> confirm
    expect(q('textarea[aria-label="Edit note content"]')).toBeNull();
  });

  it('shows a calm message on 404', async () => {
    updateProjectNote.mockRejectedValue(Object.assign(new Error('Not Found'), { status: 404 }));
    await render();
    await open('Plain');
    await click(Array.from(container.querySelectorAll<HTMLElement>('[aria-label="Edit note"]'))[1]);
    await type(q('textarea[aria-label="Edit note content"]')!, 'x');
    await click(byText('Save changes'));
    expect(q('[role="alert"]')?.textContent).toBe('Editing needs a newer Permagent service');
    // The stored body was restored behind the editor.
    expect(updateProjectNote).toHaveBeenCalledTimes(1);
  });

  it('asks before discarding unsaved changes on close', async () => {
    const confirm = vi.spyOn(window, 'confirm').mockReturnValue(false);
    await render();
    await open('Plain');
    await click(Array.from(container.querySelectorAll<HTMLElement>('[aria-label="Edit note"]'))[1]);
    await type(q('textarea[aria-label="Edit note content"]')!, 'dirty');
    await open('Plain'); // collapse attempt
    expect(confirm).toHaveBeenCalled();
    expect(q('textarea[aria-label="Edit note content"]')).not.toBeNull();
    confirm.mockReturnValue(true);
    await open('Plain');
    expect(q('textarea[aria-label="Edit note content"]')).toBeNull();
  });
});

describe('write again', () => {
  async function openMeeting() {
    await render();
    await open('Weekly sync');
  }

  it('is offered for a meeting note only', async () => {
    await openMeeting();
    expect(byText('Write again')).toBeDefined();
    await open('Weekly sync');
    await open('Plain');
    expect(byText('Write again')).toBeUndefined();
  });

  it('is not offered when the list carries no recording id', async () => {
    listProjectNotes.mockResolvedValue([{ ...meeting, recording_id: undefined }]);
    await openMeeting();
    expect(byText('Write again')).toBeUndefined();
    expect(byText('Show transcript')).toBeDefined();
  });

  it('POSTs the instruction, shows running state, then refreshes', async () => {
    await openMeeting();
    await click(byText('Write again'));
    await type(q('input[aria-label^="Instruction"]')!, '  focus on decisions ');
    expect(container.textContent).toContain('21/240');
    vi.useFakeTimers();
    await click(byText('Rewrite summary'));
    expect(regenerateMeeting).toHaveBeenCalledWith('rec-1', 'focus on decisions');
    expect(container.textContent).toContain('Writing…');
    listProjectNotes.mockClear();
    await act(async () => { await vi.advanceTimersByTimeAsync(2100); });
    expect(getMeetingTriage).toHaveBeenCalledWith('p1', 'rec-1');
    expect(listProjectNotes).toHaveBeenCalled();
    expect(container.textContent).toContain('Write-up updated.');
  });

  it('disables the action over 240 characters', async () => {
    await openMeeting();
    await click(byText('Write again'));
    await type(q('input[aria-label^="Instruction"]')!, 'x'.repeat(241));
    expect((byText('Rewrite summary') as HTMLButtonElement).disabled).toBe(true);
    await click(byText('Rewrite summary'));
    expect(regenerateMeeting).not.toHaveBeenCalled();
  });

  it('confirms first when the summary was edited by hand', async () => {
    listProjectNotes.mockResolvedValue([{ ...meeting, summary_edited: true }]);
    const confirm = vi.spyOn(window, 'confirm').mockReturnValue(false);
    await openMeeting();
    await click(byText('Write again'));
    await click(byText('Rewrite summary'));
    expect(confirm).toHaveBeenCalledWith(expect.stringContaining('replaces your edits'));
    expect(regenerateMeeting).not.toHaveBeenCalled();
    confirm.mockReturnValue(true);
    await click(byText('Rewrite summary'));
    expect(regenerateMeeting).toHaveBeenCalledWith('rec-1', undefined);
  });

  it('degrades on a service without the route', async () => {
    regenerateMeeting.mockRejectedValue(Object.assign(new Error('nf'), { status: 404 }));
    await openMeeting();
    await click(byText('Write again'));
    await click(byText('Rewrite summary'));
    expect(container.textContent).toContain('Writing again needs a newer Permagent service');
  });
});
