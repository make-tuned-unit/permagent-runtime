/**
 * @vitest-environment jsdom
 *
 * NotesPanel meeting notes: markdown rendering (safely), the collapsed
 * transcript, editing (PUT, rollback, 404), and "Write again".
 */

import { StrictMode } from 'react';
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
  it('PUTs the raw markdown and shows the saved text once the request settles', async () => {
    await render();
    await open('Plain');
    await click(Array.from(container.querySelectorAll<HTMLElement>('[aria-label="Edit note"]'))[1]);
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
    await click(Array.from(container.querySelectorAll<HTMLElement>('[aria-label="Edit note"]'))[1]);
    await type(q('textarea[aria-label="Edit note content"]')!, 'lost?');
    await click(byText('Save changes'));
    expect((q('textarea[aria-label="Edit note content"]') as HTMLTextAreaElement).value).toBe('lost?');
    expect(q('[role="alert"]')?.textContent).toContain("Couldn't save changes: boom");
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
    await click(Array.from(container.querySelectorAll<HTMLElement>('[aria-label="Edit note"]'))[1]);
    await type(q('textarea[aria-label="Edit note content"]')!, 'x');
    await click(byText('Save changes'));
    expect(q('[role="alert"]')?.textContent).toBe('Editing needs a newer Permagent service');
    // The stored body was restored behind the editor.
    expect(updateProjectNote).toHaveBeenCalledTimes(1);
  });

  it('asks inline before discarding on Cancel (no native confirm)', async () => {
    const confirm = vi.spyOn(window, 'confirm');
    await render();
    await open('Plain');
    await click(Array.from(container.querySelectorAll<HTMLElement>('[aria-label="Edit note"]'))[1]);
    await type(q('textarea[aria-label="Edit note content"]')!, 'dirty');
    await click(byText('Cancel'));
    expect(q('textarea[aria-label="Edit note content"]')).not.toBeNull();
    await click(byText('Discard changes — sure?'));
    expect(q('textarea[aria-label="Edit note content"]')).toBeNull();
    expect(confirm).not.toHaveBeenCalled();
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
    listProjectNotes.mockResolvedValue([{ ...meeting, kind: 'meeting', recording_id: undefined }]);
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
    expect(regenerateMeeting).toHaveBeenCalledWith('rec-1', 'focus on decisions', undefined);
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

  it('confirms inline first when the summary was edited by hand, and forces only after the confirm', async () => {
    listProjectNotes.mockResolvedValue([{ ...meeting, summary_edited: true }]);
    const confirm = vi.spyOn(window, 'confirm');
    await openMeeting();
    await click(byText('Write again'));
    await click(byText('Rewrite summary'));
    expect(container.textContent).toContain('replaces your edits');
    expect(regenerateMeeting).not.toHaveBeenCalled();
    await click(byText('Keep my edits'));
    expect(regenerateMeeting).not.toHaveBeenCalled();
    await click(byText('Write again'));
    await click(byText('Rewrite summary'));
    await click(byText('Replace my edits'));
    expect(regenerateMeeting).toHaveBeenCalledWith('rec-1', undefined, true);
    expect(confirm).not.toHaveBeenCalled();
  });

  it('degrades on a service without the route', async () => {
    regenerateMeeting.mockRejectedValue(Object.assign(new Error('nf'), { status: 404 }));
    await openMeeting();
    await click(byText('Write again'));
    await click(byText('Rewrite summary'));
    expect(container.textContent).toContain('Writing again needs a newer Permagent service');
  });
});

// ─── Review fixes (U1 re-review) ────────────────────────────────────────────

const PARTS = {
  summaryMarkdown: '## Decisions\n\nWe will **ship** on Friday.',
  userNotes: 'ask about pricing',
  provenance: { provider: 'local', model: 'qwen', route: 'local_only' },
  summaryEdited: false,
  updatedAt: 'v1',
  hasTranscript: true,
};
const editButtons = () => Array.from(container.querySelectorAll<HTMLButtonElement>('button[aria-label="Edit note"]'));
const textarea = () => q('textarea[aria-label^="Edit"]') as HTMLTextAreaElement | null;

describe('untrusted rendering of note text', () => {
  const IMGS = 'before\n\n![inline](https://evil.example/p.png?d=secret)\n\n![ref][1]\n\n[1]: https://evil.example/r.png?d=s2';

  it('never renders an <img> for a plain note (inline or reference form)', async () => {
    listProjectNotes.mockResolvedValue([{ ...plain, body: IMGS }]);
    await render();
    await open('Plain');
    expect(container.querySelector('img')).toBeNull();
    expect(container.textContent).toContain('https://evil.example/p.png?d=secret');
  });

  it('never renders an <img> in a meeting summary, your notes or the transcript', async () => {
    getMeeting.mockResolvedValue({ ...PARTS, summaryMarkdown: IMGS, userNotes: IMGS });
    getMeetingTranscript.mockResolvedValue({ transcript: `**You:** ${IMGS}` });
    listProjectNotes.mockResolvedValue([{ ...meeting, kind: 'meeting' }]);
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

describe('meeting notes from structured parts', () => {
  beforeEach(() => {
    getMeeting.mockResolvedValue(PARTS);
    listProjectNotes.mockResolvedValue([{ ...meeting, kind: 'meeting' }, plain]);
  });

  it('renders the parts, a caption built from provenance fields, and fetches the transcript only when opened', async () => {
    getMeetingTranscript.mockResolvedValue({ transcript: '**You:** hello [link](https://evil.example) **bold**\n**Others:** ok www.evil.example/login' });
    await render();
    await open('Weekly sync');
    expect(getMeeting).toHaveBeenCalledWith('rec-1');
    expect(q('h2')?.textContent).toBe('Decisions');
    expect(container.textContent).toContain('Summary by local/qwen. Written on-device.');
    expect(q('section[aria-label="Your notes"]')?.textContent).toContain('written by you');
    expect(getMeetingTranscript).not.toHaveBeenCalled();
    await click(byText('Show transcript'));
    expect(getMeetingTranscript).toHaveBeenCalledWith('rec-1');
    const t = q('[aria-label="Transcript"]')!;
    // Plain text: only the leading speaker labels are emphasised.
    expect(t.querySelectorAll('strong')).toHaveLength(2);
    expect(t.querySelector('a')).toBeNull();
    expect(t.textContent).toContain('[link](https://evil.example) **bold**');
  });

  it('offers Write again on recording_id alone, with or without a summary', async () => {
    getMeeting.mockResolvedValue({ ...PARTS, summaryMarkdown: null, hasTranscript: false });
    await render();
    await open('Weekly sync');
    expect(byText('Write again')).toBeDefined();
    expect(container.textContent).toContain('No write-up yet.');
    expect(byText('Show transcript')).toBeUndefined();
  });

  it('edits only the summary through the summary route, with the version it opened on', async () => {
    updateMeetingSummary.mockResolvedValue({ ...PARTS, summaryMarkdown: 'New summary', updatedAt: 'v2', summaryEdited: true });
    await render();
    await open('Weekly sync');
    await click(editButtons()[0]);
    const ta = textarea()!;
    expect(ta.value).toBe(PARTS.summaryMarkdown);
    expect(ta.value).not.toContain('ZZTRANSCRIPTZZ');
    expect(document.activeElement).toBe(ta);
    await type(ta, 'New summary');
    await click(byText('Save changes'));
    expect(updateMeetingSummary).toHaveBeenCalledWith('rec-1', 'New summary', 'v1');
    expect(updateProjectNote).not.toHaveBeenCalled();
    expect(textarea()).toBeNull();
    expect(container.textContent).toContain('New summary');
    expect(container.textContent).toContain('You edited this summary.');
    expect(document.activeElement).toBe(editButtons()[0]);
  });

  it('keeps the draft on a 409, loads the current version beside it, and rebases only when asked', async () => {
    updateMeetingSummary.mockRejectedValueOnce(Object.assign(new Error('conflict'), { status: 409 }));
    await render();
    await open('Weekly sync');
    await click(editButtons()[0]);
    await type(textarea()!, 'my draft');
    await click(byText('Save changes'));
    expect(textarea()!.value).toBe('my draft');
    expect(q('[role="alert"]')?.textContent).toContain('changed since you opened it');
    getMeeting.mockResolvedValue({ ...PARTS, summaryMarkdown: 'server text', updatedAt: 'v9' });
    await click(byText('Reload'));
    expect(q('section[aria-label="Current version"]')?.textContent).toContain('server text');
    expect(textarea()!.value).toBe('my draft');
    updateMeetingSummary.mockResolvedValue({ ...PARTS, summaryMarkdown: 'my draft', updatedAt: 'v10' });
    await click(byText('Use my draft'));
    expect(updateMeetingSummary).toHaveBeenCalledTimes(1); // nothing sent until Save
    await click(byText('Save changes'));
    expect(updateMeetingSummary).toHaveBeenLastCalledWith('rec-1', 'my draft', 'v9');
    expect(textarea()).toBeNull();
  });

  it('disables Edit while a write-up runs for that note, and Write again while it is edited', async () => {
    getMeetingTriage.mockReset().mockResolvedValue({ status: 'running', attemptCount: 1 });
    await render();
    await open('Weekly sync');
    expect(container.textContent).toContain('Writing…');
    expect(editButtons()[0].disabled).toBe(true);
    expect(editButtons()[1].disabled).toBe(false);
  });

  it('disables Write again while the note is being edited', async () => {
    await render();
    await open('Weekly sync');
    await click(editButtons()[0]);
    expect((byText('Write again') as HTMLButtonElement).disabled).toBe(true);
  });

  it('a draft survives switching to another note and back', async () => {
    await render();
    await open('Weekly sync');
    await click(editButtons()[0]);
    await type(textarea()!, 'half-written');
    await open('Plain');
    await click(editButtons()[1]);
    expect(textarea()!.value).toBe(plain.body);
    await click(editButtons()[0]);
    expect(textarea()!.value).toBe('half-written');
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
    expect(byText('Write again')).toBeDefined();
    await click(byText('Show transcript'));
    const t = q('[aria-label="Transcript"]')!;
    expect(t.querySelector('a')).toBeNull();
    expect(t.textContent).toContain('[x](https://evil.example)');
    expect(t.querySelectorAll('strong')).toHaveLength(1);
  });

  it('shows Write again for a failed write-up body that has only a transcript', async () => {
    withBody('just words');
    await render();
    await open('Weekly sync');
    expect(byText('Write again')).toBeDefined();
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

  it('cannot edit a meeting without the summary route', async () => {
    withBody(`S\n\n${PROV}\n\n## Transcript\n\nt`);
    await render();
    await open('Weekly sync');
    await click(editButtons()[0]);
    expect(textarea()).toBeNull();
    expect(updateProjectNote).not.toHaveBeenCalled();
    expect(container.textContent).toContain('Editing a meeting needs a newer Permagent service');
  });
});

describe('editing safety', () => {
  const openPlainEditor = async (idx = 1) => {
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
    await openPlainEditor();
    await type(textarea()!, 'draft A');
    await click(byText('Save changes'));
    expect(byText('Saving…')).toBeDefined();
    expect(textarea()!.readOnly).toBe(true);
    // No other note can be put into edit mode meanwhile.
    expect(editButtons()[0].disabled).toBe(true);
    await act(async () => { reject(Object.assign(new Error('boom'), { status: 500 })); });
    expect(textarea()!.value).toBe('draft A');
    expect(q('[role="alert"]')?.textContent).toContain("Couldn't save changes: boom");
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
    expect(document.activeElement).toBe(editButtons()[1]);
  });
});

describe('write again hardening', () => {
  async function openMeeting() {
    getMeeting.mockResolvedValue(PARTS);
    listProjectNotes.mockResolvedValue([{ ...meeting, kind: 'meeting' }]);
    await render();
    await open('Weekly sync');
  }
  const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });

  it('completes against the real counter: it resets to 0 on regenerate, then 1 when claimed, and ends at 1 again', async () => {
    await openMeeting();
    // Before the click the receipt reads completed with attemptCount 1 (first run succeeded first try).
    getMeetingTriage.mockReset().mockResolvedValue({ status: 'completed', attemptCount: 1 });
    regenerateMeeting.mockResolvedValue({ status: 'pending', attemptCount: 0 });
    await click(byText('Write again'));
    vi.useFakeTimers();
    await click(byText('Rewrite summary'));
    listProjectNotes.mockClear();
    getMeetingTriage.mockResolvedValue({ status: 'running', attemptCount: 1 });
    await advance(2100);
    expect(container.textContent).toContain('Writing…');
    expect(listProjectNotes).not.toHaveBeenCalled();
    getMeetingTriage.mockResolvedValue({ status: 'completed', attemptCount: 1 });
    await advance(2100);
    expect(container.textContent).toContain('Write-up updated.');
    expect(listProjectNotes).toHaveBeenCalled();
  });

  it('says so when the edited summary was kept or an edit arrived mid-run', async () => {
    await openMeeting();
    getMeetingTriage.mockReset().mockResolvedValue({ status: 'completed', summaryKept: true });
    regenerateMeeting.mockResolvedValue({ status: 'pending' });
    await click(byText('Write again'));
    vi.useFakeTimers();
    await click(byText('Rewrite summary'));
    await advance(2100);
    expect(container.textContent).toContain('Your edited summary was kept');
    expect(container.textContent).not.toContain('Write-up updated.');
  });

  it('reports the conflict wording when the edit arrived during the run', async () => {
    await openMeeting();
    getMeetingTriage.mockReset().mockResolvedValue({ status: 'completed', summaryConflict: true });
    regenerateMeeting.mockResolvedValue({ status: 'pending' });
    await click(byText('Write again'));
    vi.useFakeTimers();
    await click(byText('Rewrite summary'));
    await advance(2100);
    expect(container.textContent).toContain('Your edit arrived while it was writing — your version was kept.');
  });

  it('allows Edit once the watch has stalled (the server guards the write)', async () => {
    await openMeeting();
    getMeetingTriage.mockReset().mockResolvedValue({ status: 'running', attemptCount: 1 });
    regenerateMeeting.mockResolvedValue({ status: 'running', attemptCount: 1 });
    await click(byText('Write again'));
    vi.useFakeTimers();
    await click(byText('Rewrite summary'));
    expect(editButtons()[0].disabled).toBe(true);
    await advance(2000 * 92);
    expect(container.textContent).toContain('Still running');
    expect(editButtons()[0].disabled).toBe(false);
  });

  it('refreshes the note when a 409 is not a running job (an edit the client did not know about)', async () => {
    await openMeeting();
    getMeetingTriage.mockReset().mockResolvedValue({ status: 'completed', attemptCount: 1 });
    regenerateMeeting.mockRejectedValue(Object.assign(new Error('edited'), { status: 409 }));
    await click(byText('Write again'));
    listProjectNotes.mockClear();
    await click(byText('Rewrite summary'));
    expect(listProjectNotes).toHaveBeenCalled();
    expect(container.textContent).toContain("wasn't started");
  });

  it('attaches to the running job on a 409', async () => {
    await openMeeting();
    getMeetingTriage.mockReset().mockResolvedValue({ status: 'running', attemptCount: 4 });
    regenerateMeeting.mockRejectedValue(Object.assign(new Error('running'), { status: 409 }));
    await click(byText('Write again'));
    await click(byText('Rewrite summary'));
    expect(container.textContent).toContain('already running');
    expect(container.textContent).toContain('Writing…');
  });

  it('resumes a job that is already running when the note is opened', async () => {
    getMeetingTriage.mockReset().mockResolvedValue({ status: 'running', attemptCount: 1 });
    await openMeeting();
    expect(container.textContent).toContain('Writing…');
    expect((byText('Writing…') as HTMLButtonElement).disabled).toBe(true);
  });

  it('after the polling cap says it is still running and offers Check again', async () => {
    await openMeeting();
    getMeetingTriage.mockReset().mockResolvedValue({ status: 'running', attemptCount: 1 });
    regenerateMeeting.mockResolvedValue({ status: 'running', attemptCount: 2 });
    await click(byText('Write again'));
    vi.useFakeTimers();
    await click(byText('Rewrite summary'));
    await advance(2000 * 92);
    expect(container.textContent).toContain('Still running');
    expect(byText('Check again')).toBeDefined();
    getMeetingTriage.mockResolvedValue({ status: 'completed', attemptCount: 2 });
    await click(byText('Check again'));
    await advance(2100);
    expect(container.textContent).toContain('Write-up updated.');
  });

  it('Esc closes the instruction field', async () => {
    await openMeeting();
    await click(byText('Write again'));
    const input = q('input[aria-label^="Instruction"]')!;
    expect(document.activeElement).toBe(input);
    await act(async () => { input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    expect(q('input[aria-label^="Instruction"]')).toBeNull();
    expect(document.activeElement).toBe(byText('Write again'));
  });

  it('still completes under React.StrictMode (effects run twice in dev)', async () => {
    getMeeting.mockResolvedValue(PARTS);
    listProjectNotes.mockResolvedValue([{ ...meeting, kind: 'meeting' }]);
    await act(async () => root.render(<StrictMode><NotesPanel project={project} /></StrictMode>));
    await open('Weekly sync');
    await click(byText('Write again'));
    vi.useFakeTimers();
    await click(byText('Rewrite summary'));
    await advance(2100);
    expect(container.textContent).toContain('Write-up updated.');
  });
});


describe('review follow-ups', () => {
  beforeEach(() => {
    getMeeting.mockResolvedValue(PARTS);
    listProjectNotes.mockResolvedValue([{ ...meeting, kind: 'meeting' }, plain]);
  });

  it('does not ask for meeting parts until the note is expanded', async () => {
    await render();
    expect(getMeeting).not.toHaveBeenCalled();
    await open('Weekly sync');
    expect(getMeeting).toHaveBeenCalledTimes(1);
  });

  it('a 404 is remembered per recording: that meeting falls back, the others keep the structured view', async () => {
    getMeeting.mockReset().mockImplementation(async (id: string) => {
      if (id === 'rec-1') throw Object.assign(new Error('nf'), { status: 404 });
      return PARTS;
    });
    listProjectNotes.mockResolvedValue([{ ...meeting, kind: 'meeting' }, { ...meeting, id: 'm2', title: 'Second', recording_id: 'rec-2', kind: 'meeting' }]);
    await render();
    await open('Weekly sync');
    await open('Second');
    expect(getMeeting).toHaveBeenCalledWith('rec-2');
    await click(Array.from(container.querySelectorAll<HTMLButtonElement>('button[aria-label="Edit note"]'))[1]);
    expect(textarea()?.value).toBe(PARTS.summaryMarkdown);
    getMeeting.mockClear();
    await open('Weekly sync'); await open('Weekly sync'); // collapse and reopen the 404 one
    expect(getMeeting).not.toHaveBeenCalledWith('rec-1');
  });

  it('a 401/405 from the optional route stops probing for every meeting', async () => {
    getMeeting.mockReset().mockRejectedValue(Object.assign(new Error('no'), { status: 405 }));
    listProjectNotes.mockResolvedValue([{ ...meeting, kind: 'meeting' }, { ...meeting, id: 'm2', title: 'Second', recording_id: 'rec-2', kind: 'meeting' }]);
    await render();
    await open('Weekly sync');
    await open('Second');
    expect(getMeeting).toHaveBeenCalledTimes(1);
  });

  it('a regenerate POST that fails with a non-409 error attaches if the server started a run anyway', async () => {
    getMeeting.mockResolvedValue(PARTS);
    listProjectNotes.mockResolvedValue([{ ...meeting, kind: 'meeting' }]);
    await render();
    await open('Weekly sync');
    regenerateMeeting.mockRejectedValue(Object.assign(new Error('gateway timeout'), { status: 504 }));
    getMeetingTriage.mockReset().mockResolvedValue({ status: 'running', attemptCount: 1 });
    await click(byText('Write again'));
    await click(byText('Rewrite summary'));
    expect(container.textContent).toContain('The write-up started');
    expect(container.textContent).toContain('Writing…');
  });

  it('a second Edit click while the first one is fetching does nothing', async () => {
    const releases: Array<(v: unknown) => void> = [];
    getMeeting.mockImplementation(() => new Promise(r => { releases.push(r); }));
    await render();
    await click(editButtons()[0]);
    await click(editButtons()[0]);
    // one fetch from the expanded note, one from the first Edit click; never a third
    expect(getMeeting).toHaveBeenCalledTimes(2);
    await act(async () => { releases.forEach(r => r(PARTS)); });
    expect(container.querySelectorAll('textarea[aria-label^="Edit"]')).toHaveLength(1);
  });

  it('refuses to edit a meeting whose parts have no version, and says so in the note row', async () => {
    getMeeting.mockResolvedValue({ summaryMarkdown: 'x' }); // no updatedAt
    await render();
    await open('Weekly sync');
    await click(editButtons()[0]);
    expect(textarea()).toBeNull();
    const alert = q('#note-body-m1 [role="alert"]');
    expect(alert?.textContent).toContain('needs a newer Permagent service');
    expect(updateMeetingSummary).not.toHaveBeenCalled();
  });

  it('a transient failure opening the editor is retryable, not "needs a newer service"', async () => {
    await render();
    getMeeting.mockReset().mockRejectedValue(Object.assign(new Error('boom'), { status: 500 }));
    await click(editButtons()[0]);
    const alert = q('#note-body-m1 [role="alert"]');
    expect(alert?.textContent).toContain('Try again');
    expect(alert?.textContent).not.toContain('newer Permagent service');
    getMeeting.mockResolvedValue(PARTS);
    await click(editButtons()[0]);
    expect(textarea()?.value).toBe(PARTS.summaryMarkdown);
  });

  it('never PUTs without the version it was based on', async () => {
    listProjectNotes.mockResolvedValue([meeting, { ...plain, updated_at: undefined as unknown as string }]);
    getMeeting.mockRejectedValue(Object.assign(new Error('nf'), { status: 404 }));
    await render();
    await open('Plain');
    await click(editButtons()[1]);
    await type(textarea()!, 'x');
    await click(byText('Save changes'));
    expect(updateProjectNote).not.toHaveBeenCalled();
    expect(q('[role="alert"]')?.textContent).toContain("can't be saved safely");
  });

  it('collapsing a note parks a dirty draft and Edit brings it back', async () => {
    await render();
    await open('Plain');
    await click(editButtons()[1]);
    await type(textarea()!, 'half-written');
    await open('Plain'); // collapse: no prompt, draft kept
    expect(textarea()).toBeNull();
    await open('Plain');
    expect(container.textContent).toContain('You have an unsaved draft');
    await click(editButtons()[1]);
    expect(textarea()!.value).toBe('half-written');
  });

  it('typing in an open editor during a slow Edit click on another note is not lost', async () => {
    const releases: Array<(v: unknown) => void> = [];
    getMeeting.mockImplementation(() => new Promise(r => { releases.push(r); }));
    await render();
    await open('Plain'); // plain is collapsed-then-open; the meeting stays collapsed
    await click(editButtons()[1]);
    await type(textarea()!, 'typed before');
    await act(async () => { editButtons()[0].click(); }); // the meeting fetch is now pending
    await type(textarea()!, 'typed before, and during the fetch');
    await act(async () => { releases.forEach(r => r(PARTS)); });
    expect(textarea()!.value).toBe(PARTS.summaryMarkdown); // meeting editor is open now
    await click(editButtons()[1]);
    expect(textarea()!.value).toBe('typed before, and during the fetch');
  });

  it('ignores a held Enter in the instruction field: replace is confirmed by its button only', async () => {
    listProjectNotes.mockResolvedValue([{ ...meeting, kind: 'meeting', summary_edited: true }]);
    await render();
    await open('Weekly sync');
    await click(byText('Write again'));
    const input = q('input[aria-label^="Instruction"]')!;
    const enter = (repeat: boolean) => act(async () => { input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, repeat })); });
    await enter(false);
    expect(container.textContent).toContain('replaces your edits');
    await enter(true);
    await enter(false);
    expect(regenerateMeeting).not.toHaveBeenCalled();
    await click(byText('Replace my edits'));
    expect(regenerateMeeting).toHaveBeenCalledWith('rec-1', undefined, true);
  });

  it('shows friendly text for unknown provenance routes', async () => {
    getMeeting.mockResolvedValue({ ...PARTS, provenance: { provider: 'local', model: 'q', route: 'local_unreachable' } });
    await render();
    await open('Weekly sync');
    expect(container.textContent).toContain('The local model was unreachable.');
    expect(container.textContent).not.toContain('Route:');
  });

  it('under StrictMode a job already running at mount follows ONE poll chain', async () => {
    getMeetingTriage.mockReset().mockResolvedValue({ status: 'running', attemptCount: 1 });
    await act(async () => root.render(<StrictMode><NotesPanel project={project} /></StrictMode>));
    vi.useFakeTimers();
    await open('Weekly sync');
    getMeetingTriage.mockClear();
    await act(async () => { await vi.advanceTimersByTimeAsync(2100); });
    expect(getMeetingTriage.mock.calls.length).toBeLessThanOrEqual(1);
  });
});
