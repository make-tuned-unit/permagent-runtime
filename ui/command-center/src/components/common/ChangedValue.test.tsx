/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { ChangedValue } from './ChangedValue';
import { motionCoordinator } from './useSurfaceMotion';
import { setReduceMotion } from '../../styles/tokens';
import { resetEnteringIds, useEnteringIds } from './useEnteringIds';
import { useFlipDisclosure } from './useFlipDisclosure';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let host: HTMLDivElement; let root: Root;
beforeEach(() => { vi.useFakeTimers(); motionCoordinator.reset(); localStorage.clear(); resetEnteringIds(); host = document.createElement('div'); document.body.append(host); root = createRoot(host); });
afterEach(() => { act(() => root.unmount()); host.remove(); vi.useRealTimers(); setReduceMotion(false); vi.restoreAllMocks(); });

describe('ChangedValue', () => {
  it('first paint and an identical re-render do not animate', () => {
    act(() => root.render(<ChangedValue text="$412.00" />));
    act(() => root.render(<ChangedValue text="$412.00" />));
    expect(host.querySelector('[data-cv-old]')).toBeNull();
    expect(host.querySelector('.pa-cv__new')).toBeNull();
    expect(host.textContent).toBe('$412.00');
  });
  it('a changed text crossfades: the old text is overlaid once, then released', () => {
    act(() => root.render(<ChangedValue text="$412.00" />));
    act(() => root.render(<ChangedValue text="$430.00" />));
    expect(host.querySelector('[data-cv-old]')?.textContent).toBe('$412.00');
    expect(host.querySelector('.pa-cv__new')?.textContent).toBe('$430.00');
    act(() => { vi.advanceTimersByTime(400); });
    expect(host.querySelector('[data-cv-old]')).toBeNull();
    expect(host.textContent).toBe('$430.00');
  });
  it('Reduce Motion updates at once with no old layer', () => {
    setReduceMotion(true);
    act(() => root.render(<ChangedValue text="1" />));
    act(() => root.render(<ChangedValue text="2" />));
    expect(host.querySelector('[data-cv-old]')).toBeNull();
    expect(host.textContent).toBe('2');
  });
  it('a hidden window updates at once', () => {
    act(() => root.render(<ChangedValue text="1" />));
    Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'hidden' });
    act(() => { document.dispatchEvent(new Event('visibilitychange')); });
    act(() => root.render(<ChangedValue text="2" />));
    Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'visible' });
    act(() => { document.dispatchEvent(new Event('visibilitychange')); });
    expect(host.querySelector('[data-cv-old]')).toBeNull();
  });
});

describe('ChangedValue admission', () => {
  it('fades at most maxActiveSurfaces figures at once; the rest update at once', () => {
    const row = (v: string) => <>{[0, 1, 2, 3].map(i => <ChangedValue key={i} text={`${v}${i}`} />)}</>;
    act(() => root.render(row('a')));
    act(() => root.render(row('b')));
    expect(host.querySelectorAll('[data-cv-old]')).toHaveLength(2);
    expect(host.textContent!.endsWith('b2b3')).toBe(true);
  });
  it('user input cancels a running fade', () => {
    act(() => root.render(<ChangedValue text="1" />));
    act(() => root.render(<ChangedValue text="2" />));
    expect(host.querySelector('[data-cv-old]')).not.toBeNull();
    act(() => { document.dispatchEvent(new Event('pointerdown')); });
    expect(host.querySelector('[data-cv-old]')).toBeNull();
  });
});

describe('useEnteringIds', () => {
  function List({ ids }: { ids: string[] | null }) {
    const entering = useEnteringIds('t', ids);
    return <ul>{(ids ?? []).map(id => <li key={id} data-id={id} className={entering.has(id) ? 'pa-row-in' : undefined} />)}</ul>;
  }
  const entered = () => [...host.querySelectorAll('.pa-row-in')].map(e => e.getAttribute('data-id'));
  it('the first list is a silent baseline; only later arrivals enter, once', () => {
    act(() => root.render(<List ids={['a', 'b']} />));
    expect(entered()).toEqual([]);
    act(() => root.render(<List ids={['a', 'b']} />));
    expect(entered()).toEqual([]);
    act(() => root.render(<List ids={['c', 'a', 'b']} />));
    expect(entered()).toEqual(['c']);
    act(() => root.render(<List ids={['c', 'a', 'b']} />));
    expect(entered()).toEqual(['c']);
    act(() => { vi.advanceTimersByTime(500); });
    expect(entered()).toEqual([]);   // played once: the class comes off
  });
  it('a remount replays nothing, and a failed (null) read changes nothing', () => {
    act(() => root.render(<List ids={['a']} />));
    act(() => root.render(<List ids={['a', 'b']} />));
    act(() => root.unmount()); root = createRoot(host);
    act(() => root.render(<List ids={['a', 'b']} />));
    expect(entered()).toEqual([]);
    act(() => root.render(<List ids={null} />));
    act(() => root.render(<List ids={['a', 'b']} />));
    expect(entered()).toEqual([]);
  });
  it('animates the next arrival in a long conversation without replaying its oldest rows', () => {
    const history = Array.from({ length: 520 }, (_, i) => String(i));
    act(() => root.render(<List ids={history} />));
    act(() => root.render(<List ids={[...history, 'new']} />));
    expect(entered()).toEqual(['new']);
    act(() => { vi.advanceTimersByTime(500); });
    act(() => root.render(<List ids={['first', ...history, 'new']} />));
    expect(entered()).toEqual(['first']);
  });
  it('caps the rows that animate at once', () => {
    act(() => root.render(<List ids={['a']} />));
    act(() => root.render(<List ids={['a', ...Array.from({ length: 12 }, (_, i) => `n${i}`)]} />));
    expect(entered()).toHaveLength(6);
  });
});

describe('useFlipDisclosure', () => {
  it('measures, commits the final layout at once, then translates the neighbour by transform (no height)', () => {
    let top = 100;
    const animate = vi.fn(() => ({}) as Animation);
    Element.prototype.animate = animate as unknown as typeof Element.prototype.animate;
    function Box() {
      const { rootRef, run } = useFlipDisclosure<HTMLDivElement>();
      return <div ref={rootRef}><button onClick={() => run(() => { top = 180; })}>go</button><div data-flip data-testid="below" /></div>;
    }
    vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function () { return { top } as DOMRect; });
    act(() => root.render(<Box />));
    act(() => host.querySelector('button')!.click());
    expect(animate).toHaveBeenCalledTimes(1);
    const frames = (animate.mock.calls[0] as unknown as [Array<Record<string, string>>])[0];
    expect(frames[0].transform).toBe('translateY(-80px)');
    expect(JSON.stringify(frames)).not.toMatch(/height/);
  });
  it('Reduce Motion animates nothing', () => {
    setReduceMotion(true);
    const animate = vi.fn(() => ({}) as Animation);
    Element.prototype.animate = animate as unknown as typeof Element.prototype.animate;
    function Box() {
      const { rootRef, run } = useFlipDisclosure<HTMLDivElement>();
      return <div ref={rootRef}><button onClick={() => run(() => {})}>go</button><div data-flip /></div>;
    }
    act(() => root.render(<Box />));
    act(() => host.querySelector('button')!.click());
    expect(animate).not.toHaveBeenCalled();
  });
});
