/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { setReduceMotion, setReduceTransparency } from '../../styles/tokens';
import { motionCoordinator } from './useSurfaceMotion';
import { installCursorLight } from './cursorLight';

let card: HTMLElement; let other: HTMLElement; let dispose: () => void;
const rafs: Array<() => void> = [];
const flush = () => { const f = rafs.splice(0); f.forEach(fn => fn()); };
const ev = (type: string, target: Element, init: PointerEventInit & { relatedTarget?: Element | null } = {}) => {
  const e = new MouseEvent(type, { bubbles: true, clientX: init.clientX ?? 0, clientY: init.clientY ?? 0, relatedTarget: init.relatedTarget ?? null });
  Object.defineProperty(e, 'pointerType', { value: init.pointerType ?? 'mouse' });
  target.dispatchEvent(e);
};
const light = () => document.querySelector<HTMLElement>('.pa-light');

beforeEach(() => {
  localStorage.clear();
  motionCoordinator.reset();
  rafs.length = 0;
  vi.spyOn(globalThis, 'requestAnimationFrame').mockImplementation(cb => { rafs.push(() => cb(0)); return rafs.length; });
  vi.spyOn(globalThis, 'cancelAnimationFrame').mockImplementation(() => {});
  document.body.innerHTML = '<div id="card" data-pa-light style="width:300px;height:100px"><button>go</button></div><div id="plain">x</div><div id="btncard" data-pa-card role="button" tabindex="0">c</div>';
  card = document.getElementById('card')!; other = document.getElementById('plain')!;
  card.getBoundingClientRect = () => ({ left: 100, top: 50, width: 300, height: 100, right: 400, bottom: 150, x: 100, y: 50, toJSON() {} }) as DOMRect;
  dispose = installCursorLight();
});
afterEach(() => { dispose(); vi.restoreAllMocks(); });

describe('cursor light', () => {
  it('lights an interactive surface by transform, with at most one frame pending', () => {
    ev('pointerover', card, { clientX: 150, clientY: 80 });
    flush();
    expect(light()!.classList.contains('is-on')).toBe(true);
    expect(light()!.parentElement!.parentElement).toBe(card);
    expect(light()!.style.transform).toBe('translate3d(-90px, -110px, 0)'); // (50-140, 30-140)
    ev('pointermove', card, { clientX: 200, clientY: 90 });
    ev('pointermove', card, { clientX: 210, clientY: 95 });
    ev('pointermove', card, { clientX: 220, clientY: 99 });
    expect(rafs.length).toBe(1);
    flush();
    expect(light()!.style.transform).toBe('translate3d(-20px, -91px, 0)');
  });
  it('stops when the pointer stops: nothing is scheduled without movement', () => {
    ev('pointerover', card, { clientX: 150, clientY: 80 });
    flush();
    const before = motionCoordinator.stats().framesScheduled;
    flush(); flush();
    expect(rafs.length).toBe(0);
    expect(motionCoordinator.stats().framesScheduled).toBe(before);
    expect(motionCoordinator.stats().framesPending).toBe(0);
  });
  it('leaving fades it out', () => {
    ev('pointerover', card, { clientX: 150, clientY: 80 }); flush();
    ev('pointerout', card, { relatedTarget: other });
    expect(light()!.classList.contains('is-on')).toBe(false);
  });
  it('whole-card buttons are lit, passive things are not', () => {
    ev('pointerover', other, { clientX: 5, clientY: 5 }); flush();
    expect(light()).toBeNull();
    ev('pointerover', document.getElementById('btncard')!, { clientX: 5, clientY: 5 }); flush();
    expect(light()!.classList.contains('is-on')).toBe(true);
  });
  it('never tilts: only translate3d is ever written to the light, nothing to the card', () => {
    ev('pointerover', card, { clientX: 150, clientY: 80 }); flush();
    expect(card.style.transform).toBe('');
    expect(light()!.style.transform).toMatch(/^translate3d\(/);
  });
  it('Reduce Motion means no tracking at all', () => {
    setReduceMotion(true);
    ev('pointerover', card, { clientX: 150, clientY: 80 }); flush();
    expect(light()).toBeNull();
    expect(rafs.length).toBe(0);
  });
  it('Reduce Transparency means none at all, not even a focus emphasis', () => {
    setReduceTransparency(true);
    ev('pointerover', card, { clientX: 150, clientY: 80 }); flush();
    expect(light()).toBeNull();
    card.querySelector('button')!.matches = () => true;
    card.querySelector('button')!.dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
    expect(light()).toBeNull();
  });
  it('touch and pen pointers do not light anything', () => {
    ev('pointerover', card, { pointerType: 'touch' }); flush();
    expect(light()).toBeNull();
  });
  it('keyboard focus-visible gets the same emphasis, static', () => {
    const b = card.querySelector('button')!;
    b.matches = () => true;
    b.dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
    expect(light()!.classList.contains('is-on')).toBe(true);
    expect(light()!.classList.contains('is-static')).toBe(true);
    expect(rafs.length).toBe(0);
    b.dispatchEvent(new FocusEvent('focusout', { bubbles: true }));
    expect(light()!.classList.contains('is-on')).toBe(false);
  });
  it('a pointer focus (not focus-visible) does not add the static emphasis', () => {
    const b = card.querySelector('button')!;
    b.matches = () => false;
    b.dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
    expect(light()).toBeNull();
  });
  it('disposing removes the light and every listener', () => {
    ev('pointerover', card, { clientX: 150, clientY: 80 }); flush();
    dispose();
    expect(light()).toBeNull();
    ev('pointerover', card, { clientX: 150, clientY: 80 });
    expect(rafs.length).toBe(0);
    dispose = installCursorLight();
  });
});
