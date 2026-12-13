/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';
import { getThemedColors } from '../../styles/tokens';
import { HeroSparkline } from '../finance/FinanceHero';
import { GrowHero, heroSparkPoints } from './GrowHero';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

describe('heroSparkPoints', () => {
  it('needs two points', () => {
    expect(heroSparkPoints([])).toEqual([]);
    expect(heroSparkPoints([3])).toEqual([]);
  });
  it('puts the max at the top and the min at the bottom, left to right', () => {
    const p = heroSparkPoints([1, 5, 3]);
    expect(p[1].y).toBeLessThan(p[2].y);
    expect(p[2].y).toBeLessThan(p[0].y);
    expect(p[0].x).toBeLessThan(p[2].x);
  });
  it('a flat series does not divide by zero', () => {
    expect(heroSparkPoints([2, 2, 2]).every((q) => Number.isFinite(q.y))).toBe(true);
  });
});

describe('GrowHero and FinanceHero WebKit sparkline geometry', () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    vi.useFakeTimers();
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  it('draws in CSS pixel space without preserveAspectRatio=none or non-scaling-stroke, then clears strokeDasharray', () => {
    const resizeCbs: ResizeObserverCallback[] = [];
    vi.stubGlobal('ResizeObserver', class {
      constructor(cb: ResizeObserverCallback) { resizeCbs.push(cb); }
      observe() {}
      disconnect() {}
    });
    vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => setTimeout(() => cb(0), 0));
    vi.stubGlobal('cancelAnimationFrame', (h: number) => clearTimeout(h));

    act(() => {
      root.render(
        <div>
          <GrowHero id="grow-webkit-test" label="PAGEVIEWS (30D)" value={85081} series={[10, 12, 9, 450, 15]} colors={getThemedColors()} />
          <HeroSparkline id="fin-webkit-test" values={[100, 120, 90, 600, 110]} color="#fff" label="Net worth" />
        </div>,
      );
    });

    const growSvg = container.querySelector<SVGSVGElement>('[data-testid="grow-hero-spark"]')!;
    const finSvg = container.querySelector<SVGSVGElement>('[data-testid="finance-hero-sparkline"]')!;
    expect(growSvg.getAttribute('preserveAspectRatio')).toBeNull();
    expect(finSvg.getAttribute('preserveAspectRatio')).toBeNull();

    const growLine = growSvg.querySelector('polyline')!;
    const finLine = finSvg.querySelector('polyline')!;
    expect(growLine.getAttribute('vector-effect')).toBeNull();
    expect(finLine.getAttribute('vector-effect')).toBeNull();
    expect(growLine.getAttribute('stroke-dasharray')).toBe('1');

    act(() => {
      for (const cb of resizeCbs) cb([{ contentRect: { width: 428 } } as ResizeObserverEntry], {} as ResizeObserver);
    });
    expect(growSvg.getAttribute('viewBox')).toBe('0 0 428 64');
    const dot = growSvg.querySelector('circle')!;
    expect(Number(dot.getAttribute('cx'))).toBeCloseTo(425, 1);

    // First frame arms draw-in (`on` = true), then the settle timer removes dasharray completely.
    act(() => { vi.advanceTimersByTime(30); });
    act(() => { vi.advanceTimersByTime(1000); });
    expect(growLine.getAttribute('stroke-dasharray')).toBeNull();
    expect(finLine.getAttribute('stroke-dasharray')).toBeNull();
  });

  it('measures the real width on mount without waiting for a ResizeObserver callback', () => {
    vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
    const rect = vi.spyOn(Element.prototype, 'getBoundingClientRect')
      .mockReturnValue({ width: 428, height: 64, top: 0, left: 0, right: 428, bottom: 64, x: 0, y: 0, toJSON: () => ({}) });
    const seen: Array<string | null> = [];
    act(() => {
      root.render(<GrowHero id="grow-layout-measure" label="PAGEVIEWS (30D)" value={85081} series={[10, 12, 9, 450, 15]} colors={getThemedColors()} />);
    });
    // (jsdom cannot observe paint order; the layout-effect timing itself is by construction.)
    seen.push(container.querySelector('[data-testid="grow-hero-spark"]')!.getAttribute('viewBox'));
    expect(seen[0]).toBe('0 0 428 64');
    rect.mockRestore();
  });
});
