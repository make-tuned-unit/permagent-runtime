// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { installDetailsFallback } from './detailsFallback';

let off: () => void;
let details: HTMLDetailsElement;
let summary: HTMLElement;
let animate: ReturnType<typeof vi.fn<any[], any>>;
let finish: () => void;
let frames: Array<() => void> = [];

beforeEach(() => {
  document.body.innerHTML = '<details id="d"><summary>More</summary><p>body</p></details>';
  details = document.getElementById('d') as HTMLDetailsElement;
  summary = details.querySelector('summary')!;
  Object.defineProperty(details, 'offsetHeight', { configurable: true, get: () => (details.open ? 120 : 20) });
  Object.defineProperty(summary, 'offsetHeight', { configurable: true, get: () => 20 });
  animate = vi.fn(() => { const a: { onfinish?: () => void; oncancel?: () => void } = {}; finish = () => a.onfinish?.(); return a; });
  (details as unknown as { animate: unknown }).animate = animate;
  frames = [];
  vi.stubGlobal('requestAnimationFrame', (cb: () => void) => { frames.push(cb); return 1; });
  off = installDetailsFallback();
});
afterEach(() => { off(); vi.unstubAllGlobals(); document.documentElement.removeAttribute('data-reduce-motion'); });

it('animates the height from closed to open (the browser still opens it)', () => {
  summary.click();
  expect(details.open).toBe(true);
  frames.forEach(f => f());
  expect(animate).toHaveBeenCalledTimes(1);
  expect((animate.mock.calls[0] as unknown[][])[0]).toEqual([{ height: '20px' }, { height: '120px' }]);
});

it('holds the close until the height has animated down to the summary, then closes', () => {
  details.open = true;
  summary.click();
  expect(details.open).toBe(true);
  expect((animate.mock.calls[0] as unknown[][])[0]).toEqual([{ height: '120px' }, { height: '20px' }]);
  finish();
  expect(details.open).toBe(false);
});

it('leaves the instant toggle alone under reduced motion', () => {
  document.documentElement.setAttribute('data-reduce-motion', 'true');
  summary.click();
  expect(details.open).toBe(true);
  expect(animate).not.toHaveBeenCalled();
});
