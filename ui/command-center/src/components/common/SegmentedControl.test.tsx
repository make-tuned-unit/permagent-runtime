/**
 * @vitest-environment jsdom
 *
 * Segmented (step B5) and the shared segmentedTab() look.
 */
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { useState } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

import { Segmented } from './SegmentedControl';
import { segmentedTab } from './segmented';
import { duration, getThemedColors } from '../../styles/tokens';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let container: HTMLDivElement;
let root: Root;
beforeEach(() => { container = document.createElement('div'); document.body.appendChild(container); root = createRoot(container); });
afterEach(() => { act(() => root.unmount()); container.remove(); });
const colors = getThemedColors();
const ITEMS = [
  { key: 'a', label: 'Alpha' }, { key: 'b', label: 'Beta' }, { key: 'c', label: 'Gamma', disabled: true }, { key: 'd', label: 'Delta' },
] as const;

function Harness({ onChange }: { onChange?: (k: string) => void }) {
  const [v, setV] = useState<'a' | 'b' | 'c' | 'd'>('a');
  return <Segmented label="Views" items={ITEMS} value={v} onChange={k => { setV(k); onChange?.(k); }} />;
}
const tabs = () => [...container.querySelectorAll<HTMLButtonElement>('[role="tab"]')];
const thumb = () => container.querySelector<HTMLElement>('[data-segmented-thumb]')!;

it('is a tablist with one tab in the tab order, selected', () => {
  act(() => { root.render(<Harness />); });
  expect(container.querySelector('[role="tablist"]')!.getAttribute('aria-label')).toBe('Views');
  expect(tabs().map(t => t.tabIndex)).toEqual([0, -1, -1, -1]);
  expect(tabs()[0].getAttribute('aria-selected')).toBe('true');
  // R1-H2: the selected label is text on a raised neutral thumb.
  expect(tabs()[0].style.getPropertyValue('--pa-btn-fg')).toBe(colors.text);
});

it('moves selection with the arrow keys, skipping disabled, wrapping, Home/End', () => {
  const onChange = vi.fn();
  act(() => { root.render(<Harness onChange={onChange} />); });
  const key = (k: string) => act(() => {
    document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true }));
  });
  act(() => { tabs()[0].focus(); });
  key('ArrowRight');
  expect(onChange).toHaveBeenLastCalledWith('b');
  key('ArrowRight');
  expect(onChange).toHaveBeenLastCalledWith('d'); // skips disabled Gamma
  key('ArrowRight');
  expect(onChange).toHaveBeenLastCalledWith('a'); // wraps
  key('End');
  expect(onChange).toHaveBeenLastCalledWith('d');
  key('Home');
  expect(onChange).toHaveBeenLastCalledWith('a');
  expect(document.activeElement).toBe(tabs()[0]);
});

it('slides one indicator with transform on the smooth spring — no layout animation', () => {
  act(() => { root.render(<Harness />); });
  expect(thumb().style.transform).toBe('translateX(0%)');
  act(() => { tabs()[1].click(); });
  expect(thumb().style.transform).toBe('translateX(100%)');
  expect(thumb().style.transition).toContain(`transform ${duration.smooth}ms`);
  expect(thumb().style.transition).not.toMatch(/width|left/);
});

it('never suppresses the focus ring inline', () => {
  act(() => { root.render(<Harness />); });
  for (const t of tabs()) expect(t.style.outline).toBe('');
  expect((segmentedTab(colors, true) as Record<string, unknown>).outline).toBeUndefined();
});

it('can be a radiogroup for value selection', () => {
  act(() => { root.render(<Segmented kind="value" label="Sort" items={ITEMS} value="b" onChange={() => {}} />); });
  expect(container.querySelector('[role="radiogroup"]')).not.toBeNull();
  expect(container.querySelectorAll('[role="radio"]')[1].getAttribute('aria-checked')).toBe('true');
});
