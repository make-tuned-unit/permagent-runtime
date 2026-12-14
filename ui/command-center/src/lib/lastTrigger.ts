/**
 * The control the user last pressed (pointer down, or Enter/Space on the
 * keyboard), recorded app-wide. A modal or popover that should grow from its
 * trigger reads it instead of `document.activeElement`, which is wrong exactly
 * where it matters: WebKit does not focus a button on mouse click, and a
 * dialog with an autofocused child has already moved focus by the time its
 * layout effect runs.
 */
const INTERACTIVE = 'button, a[href], summary, [role="button"], [role="menuitem"], [role="tab"], [role="option"], [tabindex]';
const MAX_AGE_MS = 2000;

let last: { el: HTMLElement; at: number } | null = null;

function record(e: Event) {
  const target = e.target instanceof Element ? e.target : null;
  if (!target) return;
  if (e.type === 'keydown') {
    const k = (e as KeyboardEvent).key;
    if (k !== 'Enter' && k !== ' ') return;
  }
  const el = (target.closest(INTERACTIVE) ?? target) as HTMLElement;
  last = { el, at: Date.now() };
}

if (typeof document !== 'undefined') {
  document.addEventListener('pointerdown', record, true);
  document.addEventListener('keydown', record, true);
}

/** The last pressed control, if it is recent and still in the document. */
export function lastTrigger(now: number = Date.now()): HTMLElement | null {
  if (!last || now - last.at > MAX_AGE_MS || !last.el.isConnected) return null;
  return last.el;
}

export function _resetLastTriggerForTests(): void { last = null; }
