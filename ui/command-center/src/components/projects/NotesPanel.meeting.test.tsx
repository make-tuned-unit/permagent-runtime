/**
 * @vitest-environment jsdom
 *
 * NotesPanel meeting notes: markdown rendering (safely), the collapsed
 * transcript, editing (PUT, rollback, 404), and "Write again".
 */

import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

const {
  listProjectNotes, deleteProjectNote, updateProjectNote, regenerateMeeting, getMeetingTriage,
  getMeeting, getMeetingTranscript, updateMeetingSummary,
} = vi.hoisted(() => ({
  listProjectNotes: vi.fn(),
  deleteProjectNote: vi.fn(),
  updateProjectNote: vi.fn(),
  regenerateMeeting: vi.fn(),
  getMeetingTriage: vi.fn(),
  getMeeting: vi.fn(),
  getMeetingTranscript: vi.fn(),
  updateMeetingSummary: vi.fn(),
}));

vi.mock('../../lib/api', () => ({
  api: {
    listProjectNotes, deleteProjectNote, updateProjectNote, regenerateMeeting, getMeetingTriage,
    getMeeting, getMeetingTranscript, updateMeetingSummary,
  },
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
  // The saved note comes back with its new version, as the service does.
  updateProjectNote.mockReset().mockImplementation(async (_p: string, _id: string, body: string) => ({ ...plain, body, updated_at: '2026-08-10T13:00:00Z' }));
  regenerateMeeting.mockReset().mockResolvedValue(undefined);
  getMeetingTriage.mockReset().mockResolvedValue({ status: 'completed' });
  // No structured parts by default: meeting notes use the fail-closed body parse.
  getMeeting.mockReset().mockRejectedValue(Object.assign(new Error('nf'), { status: 404 }));
  getMeetingTranscript.mockReset();
  updateMeetingSummary.mockReset();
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
  const row = Array.from(container.querySelectorAll<HTMLElement>('button.pa-btn--row'))
    .find(el => el.textContent?.includes(title))!;
  await act(async () => { row.click(); });
  // A meeting row first asks the service whether it can open the meeting page.
  await act(async () => { await Promise.resolve(); await Promise.resolve(); });
}
const editButtons = () => Array.from(container.querySelectorAll<HTMLButtonElement>('[aria-label="Edit note"]'));
const textarea = () => q('textarea[aria-label="Edit note content"]') as HTMLTextAreaElement | null;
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
    expect(mine.textContent).toContain('Your notes');
    expect(mine.textContent).not.toContain('written by you');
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
  it('PUTs the raw markdown and shows the saved text once the request settles', async () => {
    await render();
    await open('Plain');
    await click(Array.from(container.querySelectorAll<HTMLElement>('[aria-label="Edit note"]'))[0]);
    const ta = q('textarea[aria-label="Edit note content"]') as HTMLTextAreaElement;
    expect(ta.value).toBe(plain.body);
    await type(ta, '## Changed\n\nnew text');
    await click(byText('Save changes'));
    expect(updateProjectNote).toHaveBeenCalledWith('p1', 'n1', '## Changed\n\nnew text', plain.updated_at);
    expect(q('textarea[aria-label="Edit note content"]')).toBeNull();
    expect(q('h2')?.textContent).toBe('Changed');
  });

  it('keeps the draft and the stored body when the save fails', async () => {
    updateProjectNote.mockRejectedValue(Object.assign(new Error('boom'), { status: 500 }));
    await render();
    await open('Plain');
    await click(Array.from(container.querySelectorAll<HTMLElement>('[aria-label="Edit note"]'))[0]);
    await type(q('textarea[aria-label="Edit note content"]')!, 'lost?');
    await click(byText('Save changes'));
    expect((q('textarea[aria-label="Edit note content"]') as HTMLTextAreaElement).value).toBe('lost?');
    expect(q('[role="alert"]')?.textContent).toContain("Couldn't save changes. Your draft is still here.");
    // The stored body was never changed: Cancel (two-step) shows the original.
    await click(byText('Cancel'));
    expect(q('textarea[aria-label="Edit note content"]')).not.toBeNull();
    await click(byText('Discard changes — sure?'));
    expect(q('textarea[aria-label="Edit note content"]')).toBeNull();
    expect(q('h2')?.textContent).toBe('Heading');
    expect(container.textContent).not.toContain('lost?');
  });

  it('shows a calm message on 404', async () => {
    updateProjectNote.mockRejectedValue(Object.assign(new Error('Not Found'), { status: 404 }));
    await render();
    await open('Plain');
    await click(Array.from(container.querySelectorAll<HTMLElement>('[aria-label="Edit note"]'))[0]);
    await type(q('textarea[aria-label="Edit note content"]')!, 'x');
    await click(byText('Save changes'));
    expect(q('[role="alert"]')?.textContent).toBe('Editing is not available in this version of Permagent yet. Your draft is still here.');
    // The stored body was restored behind the editor.
    expect(updateProjectNote).toHaveBeenCalledTimes(1);
  });

  it('asks inline before discarding on Cancel (no native confirm)', async () => {
    const confirm = vi.spyOn(window, 'confirm');
    await render();
    await open('Plain');
    await click(Array.from(container.querySelectorAll<HTMLElement>('[aria-label="Edit note"]'))[0]);
    await type(q('textarea[aria-label="Edit note content"]')!, 'dirty');
    await click(byText('Cancel'));
    expect(q('textarea[aria-label="Edit note content"]')).not.toBeNull();
    await click(byText('Discard changes — sure?'));
    expect(q('textarea[aria-label="Edit note content"]')).toBeNull();
    expect(confirm).not.toHaveBeenCalled();
  });
});

describe('untrusted rendering of note text', () => {
  const IMGS = 'before\n\n![inline](https://evil.example/p.png?d=secret)\n\n![ref][1]\n\n[1]: https://evil.example/r.png?d=s2';

  it('never renders an <img> for a plain note (inline or reference form)', async () => {
    listProjectNotes.mockResolvedValue([{ ...plain, body: IMGS }]);
    await render();
    await open('Plain');
    expect(container.querySelector('img')).toBeNull();
    expect(container.textContent).toContain('https://evil.example/p.png?d=secret');
  });

  it('never renders an <img> in a legacy meeting summary, your notes or the transcript', async () => {
    listProjectNotes.mockResolvedValue([{ ...meeting, kind: 'meeting', body: `${IMGS}\n\n## Your notes\n\n${IMGS}\n\n## Transcript\n\n**You:** ${IMGS}` }]);
    await render();
    await open('Weekly sync');
    await click(byText('Show transcript'));
    expect(container.querySelector('img')).toBeNull();
    expect(container.querySelector('a')).toBeNull();
  });

  it('keeps [warm] text and neutralises non-http links in a note', async () => {
    listProjectNotes.mockResolvedValue([{ ...plain, body: '[warm] lead [x](//evil.example) [y](mailto:a@b.co) [ok](https://ok.example)' }]);
    await render();
    await open('Plain');
    expect(container.textContent).toContain('[warm] lead');
    expect(Array.from(container.querySelectorAll('a')).map(a => a.getAttribute('href'))).toEqual(['https://ok.example']);
  });
});

describe('fallback when the service has no structured parts (fails closed)', () => {
  const PROV = '_Summary by `local/qwen`. Written on-device._';
  const withBody = (body: string) => listProjectNotes.mockResolvedValue([{ ...meeting, kind: 'meeting', body }]);

  it('treats a heading-less meeting body as plain, collapsed transcript with Write again offered', async () => {
    withBody('**You:** see www.evil.example/login and https://evil.example [x](https://evil.example) ![i](https://evil.example/i.png)');
    await render();
    await open('Weekly sync');
    expect(container.querySelector('a')).toBeNull();
    expect(container.querySelector('img')).toBeNull();
    expect(container.textContent).not.toContain('evil.example');
    expect(container.textContent).not.toContain('written by you');
    expect(byText('Write again')).toBeUndefined(); // a meeting is written again on its page
    await click(byText('Show transcript'));
    const t = q('[aria-label="Transcript"]')!;
    expect(t.querySelector('a')).toBeNull();
    expect(t.textContent).toContain('[x](https://evil.example)');
    expect(t.querySelectorAll('strong')).toHaveLength(1);
  });

  it('spoofed "## Your notes" in the summary earns no "written by you" label and no caption', async () => {
    withBody(`Intro\n\n## Your notes\n\nmodel text\n\n${PROV}\n\n## Your notes\n\nreal\n\n## Transcript\n\nt`);
    await render();
    await open('Weekly sync');
    expect(q('section[aria-label="Your notes"]')).toBeNull();
    expect(container.textContent).not.toContain('written by you');
    expect(container.textContent).not.toContain('Summary by local/qwen');
    expect(container.textContent).toContain('Intro');
    expect(container.textContent).not.toContain('model text');
  });

  it('a forged provenance line shows no caption', async () => {
    withBody(`Summary\n\n_Summary by \`local/llama\`. Written on-device._\n\n${PROV}\n\n## Transcript\n\nt`);
    await render();
    await open('Weekly sync');
    expect(container.textContent).not.toContain('Written on-device');
    await click(byText('Show transcript'));
    expect(q('[aria-label="Transcript"]')?.textContent).toContain('Summary by');
  });

  it('a meeting row has no Edit button: a meeting is edited on its page', async () => {
    withBody(`S\n\n${PROV}\n\n## Transcript\n\nt`);
    await render();
    await open('Weekly sync');
    expect(editButtons()).toHaveLength(0);
    expect(updateProjectNote).not.toHaveBeenCalled();
  });
});

describe('editing safety', () => {
  const openPlainEditor = async (idx = 0) => {
    await render();
    await open('Plain');
    await click(editButtons()[idx]);
  };

  it('a note changed under the open editor is a conflict on Save, not a silent overwrite', async () => {
    await openPlainEditor();
    await type(textarea()!, 'my edit');
    // Another device edits the note; the list reloads under the open editor.
    listProjectNotes.mockResolvedValue([meeting, { ...plain, body: 'theirs', updated_at: '2026-08-10T12:30:00Z' }]);
    await act(async () => { useCommandCenter.setState({ projectsRev: 1 }); });
    await click(byText('Save changes'));
    expect(updateProjectNote).not.toHaveBeenCalled();
    expect(q('[role="alert"]')?.textContent).toContain('changed since you opened it');
    expect(q('section[aria-label="Current version"]')?.textContent).toContain('theirs');
    expect(textarea()!.value).toBe('my edit');
    await click(byText('Use my draft'));
    await click(byText('Save changes'));
    expect(updateProjectNote).toHaveBeenCalledWith('p1', 'n1', 'my edit', '2026-08-10T12:30:00Z');
  });

  it('a 409 from the service keeps the draft and offers Reload', async () => {
    updateProjectNote.mockRejectedValue(Object.assign(new Error('conflict'), { status: 409 }));
    await openPlainEditor();
    await type(textarea()!, 'mine');
    await click(byText('Save changes'));
    expect(textarea()!.value).toBe('mine');
    expect(byText('Reload')).toBeDefined();
    listProjectNotes.mockResolvedValue([meeting, { ...plain, body: 'server body', updated_at: 'u2' }]);
    await click(byText('Reload'));
    expect(q('section[aria-label="Current version"]')?.textContent).toContain('server body');
    expect(textarea()!.value).toBe('mine');
  });

  it('stays open as "Saving…" until the request settles; a failure cannot replace another edit', async () => {
    let reject!: (e: unknown) => void;
    updateProjectNote.mockImplementation(() => new Promise((_res, rej) => { reject = rej; }));
    listProjectNotes.mockResolvedValue([meeting, plain, { ...plain, id: 'n2', title: 'Plain two' }]);
    await openPlainEditor();
    await type(textarea()!, 'draft A');
    await click(byText('Save changes'));
    expect(byText('Saving…')).toBeDefined();
    expect(textarea()!.readOnly).toBe(true);
    // No other note can be put into edit mode meanwhile.
    expect(editButtons()[1].disabled).toBe(true);
    await act(async () => { reject(Object.assign(new Error('boom'), { status: 500 })); });
    expect(textarea()!.value).toBe('draft A');
    expect(q('[role="alert"]')?.textContent).toContain("Couldn't save changes. Your draft is still here.");
    expect(container.querySelectorAll('textarea[aria-label="Edit note content"]')).toHaveLength(1);
  });

  it('a 404 for a note deleted elsewhere says so (distinct from a service without the route)', async () => {
    updateProjectNote.mockRejectedValue(Object.assign(new Error('Not Found'), { status: 404 }));
    await openPlainEditor();
    await type(textarea()!, 'x');
    listProjectNotes.mockResolvedValue([meeting]);
    await click(byText('Save changes'));
    expect(q('[role="alert"]')?.textContent).toContain('deleted elsewhere');
    expect(textarea()!.value).toBe('x');
  });

  it('Esc inside the editor asks inline before discarding, then closes and returns focus to Edit', async () => {
    await openPlainEditor();
    await type(textarea()!, 'dirty');
    const esc = () => act(async () => { textarea()!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    await esc();
    expect(byText('Discard changes — sure?')).toBeDefined();
    await esc(); // a second Esc (a held key) is not the confirmation
    expect(textarea()).not.toBeNull();
    await click(byText('Discard changes — sure?'));
    expect(textarea()).toBeNull();
    expect(document.activeElement).toBe(editButtons()[0]);
  });
});


describe('a meeting note opens the meeting page', () => {
  const PAGE_MEETING = { id: 'rec-1', projectId: 'p1', title: 'Weekly sync', updatedAt: 't#1' };
  beforeEach(() => { useCommandCenter.setState({ activeMeeting: null, activePanel: 'chat' }); });

  it('the row is one line with "Open meeting", no Edit, no Write again; clicking opens the page', async () => {
    getMeeting.mockResolvedValue(PAGE_MEETING);
    await render();
    const row = Array.from(container.querySelectorAll<HTMLElement>('button.pa-btn--row')).find(b => b.textContent?.includes('Weekly sync'))!;
    expect(row.textContent).toContain('Open meeting');
    expect(row.getAttribute('aria-expanded')).toBeNull();
    expect(editButtons()).toHaveLength(1); // only the plain note's
    expect(byText('Write again')).toBeUndefined();
    await open('Weekly sync');
    expect(getMeeting).toHaveBeenCalledWith('rec-1');
    expect(useCommandCenter.getState().activeMeeting).toEqual({ meetingId: 'rec-1', noteId: 'm1', title: 'Weekly sync' });
    expect(useCommandCenter.getState().activePanel).toBe('meetings');
  });

  it('a 404 keeps the note readable in place (the older view) and remembers it for that meeting', async () => {
    await render();
    await open('Weekly sync');
    expect(useCommandCenter.getState().activeMeeting).toBeNull();
    expect(container.textContent).toContain('Written on this Mac');
    expect(getMeeting).toHaveBeenCalledTimes(1);
    await open('Weekly sync'); // collapses, no second probe
    await open('Weekly sync');
    expect(getMeeting).toHaveBeenCalledTimes(1);
  });

  it('a 405 means the whole route is missing: no more probing for any meeting', async () => {
    getMeeting.mockRejectedValue(Object.assign(new Error('x'), { status: 405 }));
    listProjectNotes.mockResolvedValue([meeting, { ...meeting, id: 'm2', recording_id: 'rec-2', title: 'Other sync' }]);
    await render();
    await open('Weekly sync');
    await open('Other sync');
    expect(getMeeting).toHaveBeenCalledTimes(1);
    expect(useCommandCenter.getState().activeMeeting).toBeNull();
  });

  it('a transient failure says so and does not fall back', async () => {
    getMeeting.mockRejectedValue(Object.assign(new Error('boom'), { status: 500 }));
    await render();
    await open('Weekly sync');
    expect(container.textContent).toContain("Couldn't open this meeting. Try again.");
    expect(useCommandCenter.getState().activeMeeting).toBeNull();
  });
});

describe('deleting asks first', () => {
  const confirmButton = () => Array.from(document.querySelectorAll<HTMLElement>('button')).find(b => b.textContent?.trim() === 'Delete note');
  it('a note is deleted only from the dialog, and Cancel keeps it', async () => {
    deleteProjectNote.mockResolvedValue({ ok: true });
    await render();
    await click(container.querySelectorAll<HTMLElement>('[aria-label="Delete note"]')[0]);
    expect(deleteProjectNote).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('Delete this note?');
    await click(Array.from(document.querySelectorAll<HTMLElement>('button')).find(b => b.textContent?.trim() === 'Cancel'));
    expect(deleteProjectNote).not.toHaveBeenCalled();
    await click(container.querySelectorAll<HTMLElement>('[aria-label="Delete note"]')[0]);
    await click(confirmButton());
    expect(deleteProjectNote).toHaveBeenCalledWith('p1', 'n1');
  });

  it('a meeting row has no Delete: a meeting is deleted on its page, not by its note', async () => {
    await render();
    // Two rows (the meeting, then the plain note): only the plain note has a trash button.
    expect(container.querySelectorAll('[aria-label="Delete note"]')).toHaveLength(1);
    const meetingRow = Array.from(container.querySelectorAll<HTMLElement>('button.pa-btn--row')).find(b => b.textContent?.includes('Weekly sync'))!;
    expect(meetingRow.parentElement?.querySelector('[aria-label="Delete note"]')).toBeNull();
  });
});

describe('note versions', () => {
  it('an edit sends the service token (versionToken) as expectedUpdatedAt, and keeps the token it gets back', async () => {
    listProjectNotes.mockResolvedValue([{ ...plain, versionToken: '2026-08-10T12:00:00Z#4' }]);
    updateProjectNote.mockResolvedValue({ ...plain, body: 'new', updated_at: '2026-08-10T13:00:00Z', versionToken: '2026-08-10T13:00:00Z#5' });
    await render();
    await open('Plain');
    await click(editButtons()[0]);
    await type(textarea()!, 'new');
    await click(byText('Save changes'));
    expect(updateProjectNote).toHaveBeenCalledWith('p1', 'n1', 'new', '2026-08-10T12:00:00Z#4');
    await click(editButtons()[0]);
    await type(textarea()!, 'newer');
    await click(byText('Save changes'));
    expect(updateProjectNote).toHaveBeenLastCalledWith('p1', 'n1', 'newer', '2026-08-10T13:00:00Z#5');
  });

  it('a 422 for a meeting note says it is edited on its page and keeps the draft', async () => {
    updateProjectNote.mockRejectedValue(Object.assign(new Error('x'), { status: 422 }));
    await render();
    await open('Plain');
    await click(editButtons()[0]);
    await type(textarea()!, 'x');
    await click(byText('Save changes'));
    expect(q('[role="alert"]')?.textContent).toContain('edited on its meeting page');
    expect(textarea()!.value).toBe('x');
  });
});
