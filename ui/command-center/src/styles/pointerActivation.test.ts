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

type Why = 'drag' | 'feedback' | 'tracking' | 'hold' | 'interrupt' | 'helper' | 'stop';
/**
 * LOW (review): keyed by HANDLER IDENTITY per element — `file|<Tag onX=handler…`
 * or `file|addEventListener('type', handler)` — not a per-file count, so a new
 * handler cannot hide behind a removed one. `on*DownCapture` props count too.
 * The handler text is the first 50 characters, whitespace collapsed.
 */
const ALLOWED: Record<string, [Why, string]> = {
  "lib/outsideClick.ts|addEventListener('pointerdown', down)": ['helper', 'records where a press began; the close happens on the click'],
  "lib/lastTrigger.ts|addEventListener('pointerdown', record)": ['tracking', 'records the pressed control so a modal can grow from it (motion rule 1); executes nothing'],
  "lib/outsideClick.ts|addEventListener('mousedown', down)": ['helper', 'the same, for mouse events'],
  'components/projects/ProjectsView.tsx|<CardItem onPointerDown=(e) => handleCardPointerDown(e, card.id, card.titl': ['drag', 'a kanban card drag starts on the press'],
  'components/projects/ProjectsView.tsx|<div onPointerDown=e => { const el = e.currentTarget as HTMLElement;': ['drag', 'the card body forwards the press to the drag'],
  'components/projects/ProjectsView.tsx|<button onPointerDown=e => e.stopPropagation()': ['stop', 'keeps a control inside a card from starting the card drag'],
  'components/projects/ProjectsView.tsx|<TextField onPointerDown=e => e.stopPropagation()': ['stop', 'the same, for the inline field'],
  'components/projects/ProjectsView.tsx|<Button onPointerDown=e => e.stopPropagation()': ['stop', 'the same, for a card button'],
  'components/projects/ProjectsView.tsx|<span onPointerDown=e => e.stopPropagation()': ['stop', 'the same, for the card menu'],
  'components/dashboard/Dashboard.tsx|<div onPointerDown=isEditMode && !resizeId ? (e) => handlePointerDown': ['drag', 'edit-mode card drag'],
  'components/dashboard/Dashboard.tsx|<ResizeHandle onPointerDown=(e) => handleResizeDown(card.id, e)': ['drag', 'the card resize handle'],
  'components/dashboard/Dashboard.tsx|<span onPointerDown=onPointerDown': ['drag', 'the resize handle element itself'],
  'components/chat/ChatDock.tsx|<div onPointerDown=onPointerDown': ['drag', 'the dock resize handle'],
  "components/chat/ChatDock.tsx|addEventListener('pointerdown', pointer)": ['tracking', 'input modality (keyboard vs pointer) for the resize affordance'],
  "components/common/useSurfaceMotion.ts|addEventListener('pointerdown', preempt)": ['tracking', 'cancels decorative motion on any input (user input outranks it); performs no action'],
  'components/notifications/Toast.tsx|<div onPointerDown=onPointerDown': ['drag', 'swipe-to-dismiss: the press starts the drag, the release decides'],
  "components/brain/BrainScene.ts|addEventListener('mousedown', this.onMouseDown)": ['drag', 'orbiting the 3D graph'],
  "components/world/forum/ForumWalk.tsx|addEventListener('mousedown', startDrag)": ['drag', 'look-around drag in the 3D scene'],
  'components/brain/BrainView.tsx|<button onPointerDown=e => { if (interactive) { (e.currentTarget as HTML': ['feedback', 'paints the pressed fill; the click acts'],
  'components/wizard/atoms.tsx|<label onPointerDown=() => setKeyboard(false)': ['tracking', 'marks the input as pointer, so a choice does not draw the keyboard ring'],
  "components/world/forum/HabitatScene.tsx|addEventListener('pointerdown', pointer)": ['tracking', 'input modality for camera follow'],
  "components/build/paneTabCycling.ts|addEventListener('pointerdown', onPointerDown)": ['tracking', 'records which pane was last pressed, for keyboard tab cycling'],
  'components/world/forum/ForumView.tsx|<section onPointerDown=hud.wake': ['tracking', 'wakes the auto-hiding HUD; reveals, executes nothing'],
  'components/world/forum/ForumView.tsx|<section onTouchStart=hud.wake': ['tracking', 'the same, for touch'],
  "components/dashboard/HenryFollow.tsx|addEventListener('pointerdown', pause)": ['interrupt', 'pause automatic navigation before the owner clicks or starts a drag'],
  "components/world/camera/TourMode.tsx|addEventListener('pointerdown', cancel)": ['interrupt', 'any input stops the automatic camera tour (HIG: "let people cancel motion")'],
  "components/world/camera/TourMode.tsx|addEventListener('touchstart', cancel)": ['interrupt', 'the same, for touch'],
  "components/automate/SectionNav.tsx|addEventListener('pointerdown', releaseJump)": ['interrupt', 'a press hands scrolling back to the user mid smooth-jump'],
  "components/automate/SectionNav.tsx|addEventListener('touchstart', releaseJump)": ['interrupt', 'the same, for touch'],
  "components/voice/VoiceButton.tsx|<Button onPointerDown=state === 'ready' ? handlePointerDown : undefined": ['hold', 'push-to-talk: recording starts on the press and the release stops it (WCAG 2.5.2 up-reversal)'],
};

const PROP = /\bon(PointerDown|MouseDown|TouchStart)(Capture)?=\{/g;
const ADD = /addEventListener\(\s*['"](pointerdown|mousedown|touchstart)['"]\s*,\s*([^,)]+)/g;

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

/** Every pointer-down handler in the renderer, by identity. */
export function handlersIn(file: string, source: string): string[] {
  const s = strip(source);
  const out: string[] = [];
  for (const m of s.matchAll(PROP)) {
    let j = m.index! + m[0].length, depth = 1;
    for (; j < s.length && depth > 0; j++) { if (s[j] === '{') depth++; else if (s[j] === '}') depth--; }
    const handler = s.slice(m.index! + m[0].length, j - 1).replace(/\s+/g, ' ').trim().slice(0, 50);
    const tag = s.slice(s.lastIndexOf('<', m.index!)).split(/\s/)[0];
    out.push(`${file}|${tag} on${m[1]}${m[2] ?? ''}=${handler}`.trim());
  }
  for (const m of s.matchAll(ADD)) out.push(`${file}|addEventListener('${m[1]}', ${m[2].trim()})`);
  return out;
}

function live(): string[] {
  const out: string[] = [];
  for (const f of files(SRC)) {
    const r = rel(f);
    // in-scene 3D props register their own pointer handlers through R3F, not these
    if (r.startsWith('components/world/props/') || r.startsWith('components/world/areas/')) continue;
    out.push(...handlersIn(r, readFileSync(f, 'utf8')));
  }
  return out.sort();
}

describe('no action on the pointer-down (C6, WCAG 2.5.2)', () => {
  it('has only the listed, justified pointer-down handlers (by identity)', () => {
    expect(live(), 'move the action to the click (lib/outsideClick.ts for dismissal), or list the handler with why it is not an activation').toEqual(Object.keys(ALLOWED).sort());
  });

  it('sees capture props and new handlers on an element', () => {
    expect(handlersIn('x.tsx', '<div onPointerDownCapture={go} />')).toEqual(['x.tsx|<div onPointerDownCapture=go']);
    expect(handlersIn('x.tsx', "el.addEventListener('mousedown', fire);")).toEqual(["x.tsx|addEventListener('mousedown', fire)"]);
  });
});
