/**
 * @vitest-environment jsdom
 *
 * NotesPanel collapse + copy: long notes must not render their body until the
 * title row is expanded (the infinite-scroll fix), and the copy button puts
 * the full note (title + body, the note_memory_content shape) on the
 * clipboard for pasting into a coding agent.
 */

import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import React from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

const { listProjectNotes, deleteProjectNote } = vi.hoisted(() => ({
  listProjectNotes: vi.fn(),
  deleteProjectNote: vi.fn(),
}));

vi.mock('../../lib/api', () => ({
  api: { listProjectNotes, deleteProjectNote },
  apiFetch: vi.fn(),
  getApiBaseUrl: vi.fn(() => 'http://localhost:1234'),
}));

import { NotesPanel } from './NotesPanel';
import { useCommandCenter } from '../../lib/store';
import type { Project, ProjectNote } from './types';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const project = { id: 'p1', name: 'Proj' } as Project;

const note: ProjectNote = {
  id: 'n1',
  project_id: 'p1',
  title: 'Design decisions',
  body: 'A very long note body that used to stretch the panel forever.',
  memory_key: null,
  created_at: '2026-08-10T12:00:00Z',
  updated_at: '2026-08-10T12:00:00Z',
};

const untitled: ProjectNote = {
  ...note,
  id: 'n2',
  title: null,
  body: 'First line becomes the label\nrest of the body',
};

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  listProjectNotes.mockReset().mockResolvedValue([note, untitled]);
  deleteProjectNote.mockReset().mockResolvedValue({ ok: true });
  useCommandCenter.setState({ projectsRev: 0 });
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

async function render(ui: React.ReactElement) {
  await act(async () => root.render(ui));
}

function titleRow(text: string): HTMLElement {
  const row = Array.from(container.querySelectorAll<HTMLElement>('button[aria-expanded]'))
    .find(el => el.textContent?.includes(text));
  if (!row) throw new Error(`no title row containing "${text}"`);
  return row;
}

describe('NotesPanel collapsed notes', () => {
  it('hides the body until the title row is clicked, then hides again on re-click', async () => {
    await render(<NotesPanel project={project} />);
    expect(container.querySelector('input[aria-label="Note title"]')).toBeTruthy();
    expect(container.querySelector('textarea[aria-label="Note content"]')).toBeTruthy();
    expect(container.textContent).toContain('Design decisions');
    expect(container.textContent).not.toContain(note.body);

    await act(async () => { titleRow('Design decisions').click(); });
    expect(container.textContent).toContain(note.body);
    const expandedDisclosure = titleRow('Design decisions');
    expect(expandedDisclosure.getAttribute('aria-controls')).toBe('note-body-n1');
    expect(document.getElementById('note-body-n1')?.textContent).toContain(note.body);

    await act(async () => { expandedDisclosure.click(); });
    expect(container.textContent).not.toContain(note.body);
    expect(titleRow('Design decisions').hasAttribute('aria-controls')).toBe(false);
  });

  it('labels an untitled note with its first line', async () => {
    await render(<NotesPanel project={project} />);
    expect(container.textContent).toContain('First line becomes the label');
    expect(container.textContent).not.toContain('rest of the body');
  });

  it('copies title + body via the copy button without expanding the note', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });

    await render(<NotesPanel project={project} />);
    const copyBtn = Array.from(container.querySelectorAll<HTMLElement>('[aria-label="Copy note"]'))[0];
    await act(async () => { copyBtn.click(); });

    expect(writeText).toHaveBeenCalledWith(`Design decisions\n\n${note.body}`);
    expect(container.textContent).not.toContain(note.body); // still collapsed
    expect(titleRow('Design decisions').getAttribute('aria-expanded')).toBe('false');
  });

  it('exposes disclosure, copy, and delete as separate native buttons', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });

    await render(<NotesPanel project={project} />);
    const disclosure = titleRow('Design decisions');
    const copy = container.querySelector<HTMLElement>('[aria-label="Copy note"]');
    const remove = container.querySelector<HTMLElement>('[aria-label="Delete note"]');

    expect(disclosure.tagName).toBe('BUTTON');
    expect((disclosure as HTMLButtonElement).type).toBe('button');
    expect(disclosure.getAttribute('aria-expanded')).toBe('false');
    expect(copy?.tagName).toBe('BUTTON');
    expect(remove?.tagName).toBe('BUTTON');
    expect(disclosure.contains(copy)).toBe(false);
    expect(disclosure.contains(remove)).toBe(false);
    expect(copy?.closest('[role="button"]')).toBeNull();
    expect(remove?.closest('[role="button"]')).toBeNull();

    await act(async () => { copy?.click(); });
    expect(disclosure.getAttribute('aria-expanded')).toBe('false');

    // Delete asks first (a confirmation dialog), and only its confirm deletes.
    await act(async () => { remove?.click(); });
    expect(deleteProjectNote).not.toHaveBeenCalled();
    const confirm = Array.from(document.querySelectorAll<HTMLElement>('button')).find(b => b.textContent?.trim() === 'Delete note');
    await act(async () => { confirm?.click(); });
    expect(deleteProjectNote).toHaveBeenCalledWith('p1', 'n1');
    expect(container.querySelector('[aria-label="Expand note: Design decisions"]')).toBeNull();
  });
});
