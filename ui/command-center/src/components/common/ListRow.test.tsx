/**
 * @vitest-environment jsdom
 *
 * ListRow (step B6). Hover/press are CSS (`.pa-row`); asserted here is the
 * contract the CSS keys on.
 */
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

import { ListRow } from './ListRow';
import { Surface } from './Surface';
import { getThemedColors, metrics } from '../../styles/tokens';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let container: HTMLDivElement;
let root: Root;
beforeEach(() => { container = document.createElement('div'); document.body.appendChild(container); root = createRoot(container); });
afterEach(() => { act(() => root.unmount()); container.remove(); });
const row = () => container.querySelector<HTMLElement>('.pa-row')!;
const colors = getThemedColors();

it('is a real button when it opens something, and a plain row otherwise', () => {
  const onOpen = vi.fn();
  act(() => { root.render(<ListRow title="Alpha" onOpen={onOpen} />); });
  expect(row().tagName).toBe('BUTTON');
  expect(row().dataset.interactive).toBe('true');
  act(() => { row().click(); });
  expect(onOpen).toHaveBeenCalled();
  act(() => { root.render(<ListRow title="Beta" />); });
  expect(row().tagName).toBe('DIV');
  expect(row().dataset.interactive).toBeUndefined();
});

it('feeds hover/press/selected colours as custom properties so hover can land', () => {
  act(() => { root.render(<ListRow title="A" onOpen={() => {}} />); });
  expect(row().style.getPropertyValue('--pa-row-hover')).toBe(colors.fillHover);
  expect(row().style.getPropertyValue('--pa-row-active')).toBe(colors.fillActive);
  expect(row().style.background).toBe('');
});

it('reports selection as aria-selected in a listbox and aria-current otherwise', () => {
  act(() => { root.render(<ListRow title="A" role="option" onOpen={() => {}} selected />); });
  expect(row().getAttribute('role')).toBe('option');
  expect(row().getAttribute('aria-selected')).toBe('true');
  expect(row().dataset.selected).toBe('true');
  act(() => { root.render(<ListRow title="A" onOpen={() => {}} selected />); });
  expect(row().getAttribute('aria-current')).toBe('true');
});

it('disables', () => {
  const onOpen = vi.fn();
  act(() => { root.render(<ListRow title="A" onOpen={onOpen} disabled />); });
  expect((row() as HTMLButtonElement).disabled).toBe(true);
});

it('is at least a table row tall in the plain variant, and concentric in a card', () => {
  act(() => { root.render(<ListRow variant="plain" title="A" />); });
  expect(row().style.minHeight).toBe(`${metrics.row.table}px`);
  act(() => { root.render(<Surface padding={6}><ListRow title="A" /></Surface>); });
  expect(row().style.getPropertyValue('--pa-row-radius')).toBe('6px');
});

it('keeps row hover instant and never scales a full-width row (spec §4.2)', () => {
  const css = readFileSync(resolve(process.cwd(), 'src/index.css'), 'utf8');
  const base = css.slice(css.indexOf('.pa-row {'), css.indexOf('}', css.indexOf('.pa-row {')));
  expect(base).toMatch(/transition:\s*none/);
  expect(css).toMatch(/\.pa-row\[data-interactive='true'\]:active[^{]*{[^}]*transform:\s*none/);
});

it('keeps trailing controls outside the row button (R1-L2)', () => {
  const onOpen = vi.fn();
  act(() => { root.render(<ListRow title="A" onOpen={onOpen} trailing={<button id="ctl">Act</button>} />); });
  const ctl = container.querySelector('#ctl')!;
  expect(ctl.closest('button.pa-row__hit')).toBeNull();
  act(() => { container.querySelector<HTMLButtonElement>('.pa-row__hit')!.click(); });
  expect(onOpen).toHaveBeenCalledTimes(1);
});

it('takes a custom body as a pressable row and forwards trigger props (C2)', () => {
  const onOpen = vi.fn();
  const onEnter = vi.fn();
  let el: HTMLElement | null = null;
  act(() => {
    root.render(
      <ListRow onOpen={onOpen} label="Open goal" onMouseEnter={onEnter} aria-describedby="tip"
        ref={n => { el = n; }}>
        <div id="body">Clamped title</div>
      </ListRow>,
    );
  });
  // Block content and controls cannot live in a <button>: a custom body is a
  // pressable element with the row recipe, keyboard-operable on its own.
  expect(row().tagName).toBe('DIV');
  expect(row().getAttribute('role')).toBe('button');
  expect(row().tabIndex).toBe(0);
  expect(row().getAttribute('aria-label')).toBe('Open goal');
  expect(row().dataset.interactive).toBe('true');
  expect(row().className).toContain('pa-row');
  expect(container.querySelector('#body')!.parentElement).toBe(row());
  // What a wrapping Tooltip attaches reaches the root.
  expect(el).toBe(row());
  expect(row().getAttribute('aria-describedby')).toBe('tip');
  act(() => { row().dispatchEvent(new MouseEvent('mouseover', { bubbles: true })); });
  expect(onEnter).toHaveBeenCalled();
  act(() => { row().dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })); });
  expect(onOpen).toHaveBeenCalledTimes(1);
});

it('lights a hover group while hovered or holding focus, and reveals by opacity (C2)', () => {
  const css = readFileSync(resolve(process.cwd(), 'src/index.css'), 'utf8');
  expect(css).toMatch(/\.pa-hover-group:focus-within\s*{[^}]*--pa-hover-fill/);
  expect(css).toMatch(/\.pa-hover-group:focus-within \.pa-reveal\s*{[^}]*opacity:\s*1/);
  // Hidden by opacity, never visibility/display: a revealed control must stay
  // reachable by Tab, and focusing it is what reveals it.
  const reveal = css.slice(css.indexOf('.pa-reveal {'), css.indexOf('}', css.indexOf('.pa-reveal {')));
  expect(reveal).toMatch(/opacity:\s*0/);
  expect(reveal).not.toMatch(/visibility|display/);
});

it('the glass variant keeps the inset shape but rests on fillSubtle, not the deeper fill', () => {
  act(() => { root.render(<ListRow variant="inset" title="A" />); });
  expect(row().style.getPropertyValue('--pa-row-bg')).toBe(colors.bgDeeper);
  act(() => { root.render(<ListRow variant="glass" title="A" />); });
  expect(row().style.getPropertyValue('--pa-row-bg')).toBe(colors.fillSubtle);
  expect(row().style.border).toContain('1px solid');
  expect(row().style.padding).not.toBe('');
});
