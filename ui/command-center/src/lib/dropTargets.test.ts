/**
 * Drop-target registry: files dropped on Permagent reach Henry ONLY through a
 * chat surface (the dock / chat window with its composer). A tab's main content
 * must never be a page-wide drop zone (owner report 2026-11-26). Legitimate
 * feature boxes (Finance CSV, Project documents) are explicit, bordered boxes
 * that do not use the chat <DropZone> component.
 */
import { describe, expect, it, vi } from 'vitest';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { registerDropZone, pickDropZone, type FileDropZone } from './native-drag-drop';

const SRC = join(__dirname, '..');
const CHAT_SURFACES = new Set(['components/chat/ChatView.tsx', 'components/chat/DropZone.tsx', 'ChatApp.tsx']);

function walk(dir: string, out: string[] = []): string[] {
  for (const name of readdirSync(dir)) {
    const p = join(dir, name);
    if (statSync(p).isDirectory()) walk(p, out);
    else if (/\.tsx$/.test(name) && !/\.test\.tsx$/.test(name)) out.push(p);
  }
  return out;
}

describe('drop target registry', () => {
  it('only chat surfaces mount the chat <DropZone>', () => {
    const offenders = walk(SRC)
      .filter(f => /<DropZone[\s>]/.test(readFileSync(f, 'utf8')))
      .map(f => f.slice(SRC.length + 1))
      .filter(rel => !CHAT_SURFACES.has(rel));
    expect(offenders).toEqual([]);
  });

  it('the app shell no longer wraps tab content in a drop zone', () => {
    const app = readFileSync(join(SRC, 'App.tsx'), 'utf8');
    expect(app).not.toMatch(/DropZone/);
    expect(app).not.toMatch(/workspace-chat-fallback/);
  });

  it('a drop outside every registered chat zone matches nothing', () => {
    const rect = { left: 800, top: 0, right: 1200, bottom: 800, width: 400, height: 800 };
    const dock: FileDropZone = {
      id: 'chat-dock-drop', priority: 20, onDrop: vi.fn(),
      getElement: () => ({ getBoundingClientRect: () => rect }) as unknown as HTMLElement,
    };
    registerDropZone(dock);
    expect(pickDropZone([dock], { x: 100, y: 100 }, 1)).toBeNull();
    expect(pickDropZone([dock], { x: 900, y: 100 }, 1)?.id).toBe('chat-dock-drop');
  });
});