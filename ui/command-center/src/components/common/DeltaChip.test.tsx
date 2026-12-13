/** @vitest-environment jsdom */
import { afterEach, beforeEach, expect, it } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

import { DeltaChip } from './DeltaChip';
import { getThemedColors } from '../../styles/tokens';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let container: HTMLDivElement;
let root: Root;
beforeEach(() => { container = document.createElement('div'); document.body.appendChild(container); root = createRoot(container); });
afterEach(() => { act(() => root.unmount()); container.remove(); });

it('shows the figure, the comparison label and a direction arrow', () => {
  act(() => { root.render(<DeltaChip text="+3.8%" tone="good" up label="vs last month" />); });
  const chip = container.querySelector<HTMLElement>('[data-testid="delta-chip"]')!;
  expect(chip.textContent).toBe('+3.8%vs last month');
  expect(chip.querySelector('svg')).not.toBeNull();
});

it('inks good, bad and flat differently and takes a test id', () => {
  const c = getThemedColors();
  const ink = (tone: 'good' | 'bad' | 'flat') => {
    act(() => { root.render(<DeltaChip text="1" tone={tone} up={false} testId="x" />); });
    const probe = document.createElement('span');
    const chip = container.querySelector<HTMLElement>('[data-testid="x"]')!;
    probe.style.color = tone === 'good' ? c.success : tone === 'bad' ? c.danger : c.textMuted;
    return [chip.style.color, probe.style.color];
  };
  for (const tone of ['good', 'bad', 'flat'] as const) { const [got, want] = ink(tone); expect(got).toBe(want); }
});
