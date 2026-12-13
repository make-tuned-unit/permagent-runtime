/**
 * The cursor light: glass catches light under the pointer ("responds to you",
 * live containers 2026-11-24).
 *
 * ONE pre-painted spot (`.pa-light`, a static radial gradient from
 * `--pa-cursor-light`) is parented into whichever interactive surface the
 * pointer is over and moved by `transform`. Nothing else moves.
 *
 *  - Surfaces are those marked `data-pa-light` and whole-card buttons
 *    (`[data-pa-card][role=button]`): genuinely interactive glass only.
 *  - Bounds are cached when the pointer enters (and again after a scroll).
 *  - One rAF is pending at most, scheduled by the motion coordinator's
 *    counted scheduler; when the pointer stops, no frame is scheduled.
 *  - It never tilts or scales the card or its text.
 *  - Reduce Motion: no tracking, no pointer light. Reduce Transparency: none
 *    at all. A coarse pointer or an inactive window: none.
 *  - Keyboard focus (`:focus-visible`) gets the same emphasis, STATIC (not
 *    under Reduce Transparency).
 */
import { getReduceMotion, getReduceTransparency } from '../../styles/tokens';
import { SIGNAL } from '../../styles/glassPlanes';
import { motionCoordinator } from './useSurfaceMotion';
import { readWindowActive } from '../../lib/windowActivity';
import '../../styles/surfaceMotion.css';

const SELECTOR = '[data-pa-light], [data-pa-card][role="button"]';

let installed: (() => void) | null = null;

export function installCursorLight(doc: Document = document): () => void {
  if (installed) return installed;
  const clip = doc.createElement('span');
  clip.className = 'pa-light-clip';
  clip.setAttribute('aria-hidden', 'true');
  const light = doc.createElement('span');
  light.className = 'pa-light';
  clip.appendChild(light);

  let surface: HTMLElement | null = null;
  let rect: DOMRect | null = null;
  let dirty = false;
  let x = 0;
  let y = 0;
  let frame: number | null = null;
  let focusSurface: HTMLElement | null = null;

  const half = SIGNAL.lightSize / 2;
  const place = (px: number, py: number) => {
    light.style.transform = `translate3d(${Math.round(px - half)}px, ${Math.round(py - half)}px, 0)`;
  };
  const attach = (el: HTMLElement) => {
    if (clip.parentElement !== el) el.appendChild(clip);
  };
  const off = () => {
    light.classList.remove('is-on', 'is-static');
    surface = null;
    rect = null;
    if (frame !== null) { motionCoordinator.cancelFrame(frame); frame = null; }
  };
  const canTrack = () => !getReduceMotion() && !getReduceTransparency() && readWindowActive();

  const apply = () => {
    frame = null;
    if (!surface) return;
    if (dirty || !rect) { rect = surface.getBoundingClientRect(); dirty = false; }
    place(x - rect.left, y - rect.top);
    light.classList.add('is-on');
  };

  const onOver = (e: PointerEvent) => {
    if (e.pointerType === 'touch' || e.pointerType === 'pen') return;
    const el = (e.target as Element | null)?.closest?.(SELECTOR) as HTMLElement | null;
    if (!el) { if (surface) off(); return; }
    if (el === surface) return;
    if (!canTrack()) { if (surface) off(); return; }
    if (surface) off();
    surface = el;
    rect = el.getBoundingClientRect();
    dirty = false;
    x = e.clientX; y = e.clientY;
    attach(el);
    place(x - rect.left, y - rect.top);
    light.classList.remove('is-static');
    // The light fades in at the pointer's own position: one frame to commit the transform first.
    frame = motionCoordinator.scheduleFrame(apply);
  };
  const onMove = (e: PointerEvent) => {
    if (!surface) return;
    x = e.clientX; y = e.clientY;
    if (frame === null) frame = motionCoordinator.scheduleFrame(apply);
  };
  const onOut = (e: PointerEvent) => {
    if (!surface) return;
    const to = e.relatedTarget as Node | null;
    if (to && surface.contains(to)) return;
    off();
  };
  const onScroll = () => { dirty = true; };

  const onFocusIn = (e: FocusEvent) => {
    const el = (e.target as Element | null)?.closest?.(SELECTOR) as HTMLElement | null;
    if (!el || getReduceTransparency()) return;
    const t = e.target as HTMLElement;
    if (typeof t.matches === 'function' && !t.matches(':focus-visible')) return;
    if (surface) return; // the pointer already lights it
    focusSurface = el;
    attach(el);
    const r = el.getBoundingClientRect();
    place(r.width * 0.22, r.height * 0.1);
    light.classList.add('is-on', 'is-static');
  };
  const onFocusOut = (e: FocusEvent) => {
    if (!focusSurface) return;
    const to = e.relatedTarget as Node | null;
    if (to && focusSurface.contains(to)) return;
    focusSurface = null;
    if (!surface) light.classList.remove('is-on', 'is-static');
  };
  const onWindow = () => { if (!readWindowActive()) off(); };

  doc.addEventListener('pointerover', onOver, { passive: true });
  doc.addEventListener('pointermove', onMove, { passive: true });
  doc.addEventListener('pointerout', onOut, { passive: true });
  doc.addEventListener('scroll', onScroll, { capture: true, passive: true });
  doc.addEventListener('focusin', onFocusIn);
  doc.addEventListener('focusout', onFocusOut);
  doc.addEventListener('visibilitychange', onWindow);

  installed = () => {
    doc.removeEventListener('pointerover', onOver);
    doc.removeEventListener('pointermove', onMove);
    doc.removeEventListener('pointerout', onOut);
    doc.removeEventListener('scroll', onScroll, { capture: true });
    doc.removeEventListener('focusin', onFocusIn);
    doc.removeEventListener('focusout', onFocusOut);
    doc.removeEventListener('visibilitychange', onWindow);
    off();
    clip.remove();
    installed = null;
  };
  return installed;
}
