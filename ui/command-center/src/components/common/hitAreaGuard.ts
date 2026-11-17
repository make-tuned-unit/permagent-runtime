/**
 * A guard for extended hit areas (A6). A control under 24px gets an invisible
 * `::after` extension (index.css `.pa-btn[data-size=…]` / `[data-hit='extend']`)
 * that can sit over its neighbour. When the neighbour is DESTRUCTIVE — a click
 * in the gap would remove, delete, close or discard — that is a data-loss bug,
 * so one of the two must opt out with `hitArea="none"` (`data-hit="none"`).
 *
 * jsdom has no layout, so "within the extension distance" is read as "an
 * adjacent sibling": the controls that can touch are the ones next to each
 * other in the same parent. Use `findHitAreaConflicts(container)` in any
 * rendered-DOM test; it returns one message per conflict.
 */
const DESTRUCTIVE = /\b(remove|delete|close|discard|dismiss)\b/i;

/** Whether the control carries an extended hit area. */
export function hasExtension(el: HTMLElement): boolean {
  if (el.dataset.hit === 'none') return false;
  return el.dataset.hit === 'extend' || el.dataset.size === 'small' || el.dataset.size === 'mini';
}

export function isDestructive(el: HTMLElement): boolean {
  if (el.hasAttribute('data-destructive')) return true;
  return DESTRUCTIVE.test(el.getAttribute('aria-label') ?? el.textContent ?? '');
}

const controls = (root: ParentNode) => Array.from(root.querySelectorAll<HTMLElement>('button, [role="button"], a[href]'));

export function findHitAreaConflicts(root: ParentNode): string[] {
  const all = controls(root);
  const out = new Map<string, string>();
  for (const el of all) {
    const neighbours = [el.previousElementSibling, el.nextElementSibling]
      .filter((n): n is HTMLElement => n instanceof HTMLElement && all.includes(n));
    for (const n of neighbours) {
      const pair = [el, n];
      const extended = pair.some(hasExtension);
      const destructive = pair.some(isDestructive);
      const optedOut = pair.some(c => c.dataset.hit === 'none');
      if (extended && destructive && !optedOut) {
        const name = (c: HTMLElement) => (c.getAttribute('aria-label') ?? c.textContent ?? '').trim();
        const [a, b] = [name(el), name(n)].sort();
        out.set(`${a}|${b}`, `"${a}" sits beside "${b}" and one of them has an extended hit area; set hitArea="none" on one`);
      }
    }
  }
  return [...out.values()];
}
