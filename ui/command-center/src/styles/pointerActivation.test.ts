/**
 * Actions fire on pointer-UP (C6; validation report T9, WCAG 2.5.2 Pointer
 * Cancellation): "The down-event of the pointer is not used to execute any
 * part of the function." Press FEEDBACK on the down-event is fine — the
 * `:active` state, a ref'd style — but the click is what acts.
 *
 * C6 moved the ones that acted on the press: outside-press dismissal of the
 * Popover primitive, the notification tray, the bookmarks sets menu, the
 * project chip dropdown, the wizard select, the model picker and the World
 * appearance menu now close on the CLICK (lib/outsideClick.ts), and the
 * meeting picker's scrim forwards its click on click, not mousedown.
 *
 * Every pointer-down handler left in the renderer is listed here with the
 * reason it is not an activation; a new one fails until it is either moved to
 * the click or added here with its reason. The exceptions are WCAG's own:
 * drags (the function needs the down-event), feedback and state tracking (no
 * function executes), and press-and-hold whose up-event reverses it.
 */
import { describe, expect, it } from 'vitest';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, relative, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const SRC = fileURLToPath(new URL('..', import.meta.url));

type Why = 'drag' | 'feedback' | 'tracking' | 'hold' | 'interrupt' | 'helper';
/** file -> [count, why, note] */
const ALLOWED: Record<string, [number, Why, string]> = {
  'lib/outsideClick.ts': [2, 'helper', 'records where a press began; the close happens on the click'],
  'components/projects/ProjectsView.tsx': [6, 'drag', 'a kanban card drag starts on the press; the other five stop that drag reaching the board from controls inside a card'],
  'components/dashboard/Dashboard.tsx': [3, 'drag', 'edit-mode card drag and the resize handle'],
  'components/chat/ChatDock.tsx': [2, 'drag', 'the dock resize handle; and input-modality tracking (keyboard vs pointer) for the resize affordance'],
  'components/notifications/Toast.tsx': [1, 'drag', 'swipe-to-dismiss: the press starts the drag, the release decides'],
  'components/brain/BrainScene.ts': [1, 'drag', 'orbiting the 3D graph'],
  'components/world/forum/ForumWalk.tsx': [1, 'drag', 'look-around drag in the 3D scene'],
  'components/brain/BrainView.tsx': [1, 'feedback', 'paints the pressed fill on the down-event; the click acts'],
  'components/wizard/atoms.tsx': [1, 'tracking', 'marks the input as pointer, so a choice does not draw the keyboard ring'],
  'components/world/forum/HabitatScene.tsx': [1, 'tracking', 'input-modality tracking for camera follow'],
  'components/build/paneTabCycling.ts': [1, 'tracking', 'records which pane was last pressed, for keyboard tab cycling; nothing executes'],
  'components/world/forum/ForumView.tsx': [2, 'tracking', 'wakes the auto-hiding HUD (pointer and touch); reveals, executes nothing'],
  'components/world/camera/TourMode.tsx': [2, 'interrupt', 'any input stops the automatic camera tour (HIG: "let people cancel motion")'],
  'components/automate/SectionNav.tsx': [2, 'interrupt', 'a press hands scrolling back to the user mid smooth-jump'],
  'components/voice/VoiceButton.tsx': [1, 'hold', 'push-to-talk: recording starts on the press and the release stops it (WCAG 2.5.2 up-reversal)'],
};

const HANDLER = /\bon(?:PointerDown|MouseDown|TouchStart)=|addEventListener\(\s*['"](?:pointerdown|mousedown|touchstart)['"]/g;

function files(dir: string, out: string[] = []): string[] {
  for (const entry of readdirSync(dir)) {
    if (entry === 'node_modules' || entry === '__snapshots__') continue;
    const p = join(dir, entry);
    if (statSync(p).isDirectory()) files(p, out);
    else if (/\.tsx?$/.test(entry) && !/\.(test|spec)\.tsx?$/.test(entry)) out.push(p);
  }
  return out;
}
const rel = (f: string) => relative(SRC, f).split(sep).join('/');
const strip = (s: string) => s.replace(/\/\*[\s\S]*?\*\//g, '').replace(/(^|[\s;{}(,])\/\/[^\n]*/g, '$1');

function live(): Record<string, number> {
  const out: Record<string, number> = {};
  for (const f of files(SRC)) {
    const r = rel(f);
    // in-scene 3D props register their own pointer handlers through R3F, not these
    if (r.startsWith('components/world/props/') || r.startsWith('components/world/areas/')) continue;
    const n = (strip(readFileSync(f, 'utf8')).match(HANDLER) ?? []).length;
    if (n > 0) out[r] = n;
  }
  return out;
}

describe('no action on the pointer-down (C6, WCAG 2.5.2)', () => {
  it('has only the listed, justified pointer-down handlers', () => {
    const expected = Object.fromEntries(Object.entries(ALLOWED).map(([f, [n]]) => [f, n]));
    expect(live(), 'move the action to the click (lib/outsideClick.ts for dismissal), or list the site with why it is not an activation').toEqual(expected);
  });
});
