// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { setDensity, setReduceMotion, setTheme } from './tokens';
import { useTheme } from './useTheme';

function ColorOnly() {
  const { colors } = useTheme();
  return <span>{colors.text}</span>;
}

function Preferences() {
  const { density, reduceMotion } = useTheme();
  return <output>{density} {reduceMotion ? 'reduced' : 'full'}</output>;
}

it('does no storage reads or document writes per color-only row and keeps preferences reactive', () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const host = document.createElement('div');
  const root = createRoot(host);
  const motion = new MutationObserver(() => {});
  try {
    setTheme('dark');
    setReduceMotion(false);
    const reads = vi.spyOn(Storage.prototype, 'getItem');
    motion.observe(document.documentElement, { attributeFilter: ['data-reduce-motion'] });
    const rows = Array.from({ length: 100 }, (_, i) => <ColorOnly key={i} />);
    act(() => root.render(<>{rows}</>));
    expect(reads.mock.calls.length).toBe(0);
    expect(motion.takeRecords()).toHaveLength(0);

    const dark = host.querySelector('span')!.textContent;
    act(() => root.render(<>{rows}<Preferences /></>));
    expect(host.querySelector('output')!.textContent).toBe('default full');
    act(() => setReduceMotion(true));
    expect(motion.takeRecords()).toHaveLength(1);
    expect(document.documentElement.dataset.reduceMotion).toBe('true');
    act(() => { setTheme('silver'); setDensity('compact'); });
    expect(host.querySelector('span')!.textContent).not.toBe(dark);
    expect(host.querySelector('output')!.textContent).toBe('compact reduced');
    expect(motion.takeRecords()).toHaveLength(0);
  } finally {
    motion.disconnect();
    act(() => root.unmount());
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    localStorage.clear();
    setTheme('dark');
  }
});
