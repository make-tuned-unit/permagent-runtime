/**
 * @vitest-environment jsdom
 *
 * Field primitives (step B4). Hover/focus/invalid/disabled are CSS
 * (`.pa-field` in index.css); what is asserted here is the contract the CSS
 * keys on, and that nothing writes the inline outline that kills the ring.
 */
import { afterEach, beforeEach, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

import { FieldGroup, SearchField, Select, TextArea, TextField } from './Field';
import { getThemedColors, metrics } from '../../styles/tokens';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let container: HTMLDivElement;
let root: Root;
beforeEach(() => { container = document.createElement('div'); document.body.appendChild(container); root = createRoot(container); });
afterEach(() => { act(() => root.unmount()); container.remove(); });
const q = <T extends HTMLElement>(sel: string) => container.querySelector<T>(sel)!;
const colors = getThemedColors();

it('is a .pa-field with its height and colours from tokens', () => {
  act(() => { root.render(<TextField aria-label="Name" />); });
  const input = q<HTMLInputElement>('input');
  expect(input.className).toBe('pa-field');
  expect(input.style.getPropertyValue('--pa-field-h')).toBe(`${metrics.field.regular}px`);
  expect(input.style.getPropertyValue('--pa-field-bg')).toBe(colors.inputBg);
  expect(input.style.getPropertyValue('--pa-field-placeholder')).toBe(colors.textMuted);
  expect(input.style.outline).toBe('');
});

it('has a small size', () => {
  act(() => { root.render(<TextField aria-label="n" size="small" />); });
  expect(q('input').style.getPropertyValue('--pa-field-h')).toBe(`${metrics.field.small}px`);
});

it('reports invalid and disabled to CSS and assistive tech', () => {
  act(() => { root.render(<TextField aria-label="n" invalid disabled />); });
  const input = q<HTMLInputElement>('input');
  expect(input.getAttribute('aria-invalid')).toBe('true');
  expect(input.disabled).toBe(true);
});

it('draws a prefix/suffix group that carries the ring on :focus-within', () => {
  act(() => { root.render(<TextField aria-label="Amount" prefix="$" suffix="USD" invalid />); });
  const group = q('.pa-field--group');
  expect(group.dataset.invalid).toBe('true');
  expect(q('input').className).toBe('pa-field__input');
  expect(group.textContent).toContain('USD');
});

it('makes a search field a searchbox with a glyph', () => {
  act(() => { root.render(<SearchField aria-label="Search" />); });
  expect(q<HTMLInputElement>('input').type).toBe('search');
  expect(q('.pa-field__affix svg')).not.toBeNull();
});

it('styles textarea and select with the same recipe', () => {
  act(() => {
    root.render(<>
      <TextArea aria-label="Notes" />
      <Select aria-label="Pick"><option>a</option></Select>
    </>);
  });
  expect(q('textarea').className).toBe('pa-field');
  expect(q('select').className).toContain('pa-field--select');
  expect(q('.pa-field__chevron svg')).not.toBeNull();
});

it('keeps every state in the stylesheet, on tokens', () => {
  const css = readFileSync(resolve(process.cwd(), 'src/index.css'), 'utf8');
  for (const sel of ['.pa-field:hover', ".pa-field[aria-invalid='true']", '.pa-field:disabled', '.pa-field--group:focus-within']) {
    expect(css).toContain(sel);
  }
  expect(css).toMatch(/\.pa-field,\s*\.pa-field--group\s*{[^}]*border-radius:\s*var\(--pa-shape-field/);
});

it('wires label, description and error to the control (R1-M3)', () => {
  act(() => { root.render(<TextField label="Name" description="As on your card" error="Required" />); });
  const input = q<HTMLInputElement>('input');
  const label = q<HTMLLabelElement>('label');
  expect(label.htmlFor).toBe(input.id);
  expect(input.getAttribute('aria-invalid')).toBe('true');
  const describedBy = input.getAttribute('aria-describedby')!.split(' ');
  expect(describedBy).toHaveLength(2);
  for (const id of describedBy) expect(document.getElementById(id)).not.toBeNull();
  // The error is text with a glyph, not only a red rim.
  expect(document.getElementById(describedBy[1])!.textContent).toContain('Required');
  expect(document.getElementById(describedBy[1])!.querySelector('svg')).not.toBeNull();
});

it('keeps the invalid rim through hover, and strengthens the rim under Increase Contrast', () => {
  const css = readFileSync(resolve(process.cwd(), 'src/index.css'), 'utf8');
  expect(css).toContain(".pa-field:hover:not(:disabled):not(:focus):not([aria-invalid='true'])");
  expect(css).toMatch(/:root\[data-increase-contrast='true'\] \.pa-field:not\(\[aria-invalid='true'\]\)/);
});

it('FieldGroup: a multi-line field that draws the ring for the textarea it holds (C2)', () => {
  act(() => {
    root.render(
      <FieldGroup invalid style={{ padding: 6 }}>
        <TextArea grouped aria-label="Message" style={{ height: 60 }} />
        <button type="button">Send</button>
      </FieldGroup>,
    );
  });
  const group = q<HTMLDivElement>('.pa-field--group');
  expect(group.classList.contains('pa-field--multiline')).toBe(true);
  expect(group.dataset.invalid).toBe('true');
  expect(group.style.getPropertyValue('--pa-field-bg')).toBe(colors.inputBg);
  expect(group.querySelector(':scope > textarea')?.className).toBe('pa-field__input');
  // The caller's auto-grow height stays inline, where it beats the recipe.
  expect(q<HTMLTextAreaElement>('textarea').style.height).toBe('60px');
  const css = readFileSync(resolve(process.cwd(), 'src/index.css'), 'utf8');
  // Grows with its text rather than holding the 24px field height…
  expect(css).toMatch(/\.pa-field--multiline\s*{[^}]*height:\s*auto/);
  // …and the ring is the group's (:focus-within); the inner one is made
  // transparent, never removed.
  expect(css).toMatch(/\.pa-field--group:focus-within\s*{[^}]*outline:/);
  expect(css).toMatch(/\.pa-field--group > \.pa-field__input:focus-visible\s*{\s*outline-color:\s*transparent/);
});

it('Select: layout for its wrapper goes through wrapperStyle (C5)', () => {
  act(() => {
    root.render(
      <Select aria-label="Model" wrapperStyle={{ display: 'flex', width: '100%' }} style={{ fontWeight: 600 }}>
        <option>a</option>
      </Select>,
    );
  });
  const select = q<HTMLSelectElement>('select');
  const wrapper = select.parentElement as HTMLElement;
  expect(wrapper.style.width).toBe('100%');
  expect(wrapper.style.display).toBe('flex');
  expect(wrapper.style.position).toBe('relative');
  // `style` still lands on the control, beside its full-width default.
  expect(select.style.fontWeight).toBe('600');
  expect(select.style.width).toBe('100%');
});

it('renders an id only when the caller gave one or a label/description/error points at it (R2-M5)', () => {
  act(() => { root.render(<><TextField aria-label="bare" /><TextArea aria-label="bare area" /></>); });
  expect(q('input').hasAttribute('id')).toBe(false);
  expect(q('textarea').hasAttribute('id')).toBe(false);
  act(() => { root.render(<TextField id="mine" aria-label="own" />); });
  expect(q('input').id).toBe('mine');
  act(() => { root.render(<TextField label="Name" description="Shown to others" />); });
  const input = q<HTMLInputElement>('input');
  expect(input.id).not.toBe('');
  expect(q('label').getAttribute('for')).toBe(input.id);
  expect(input.getAttribute('aria-describedby')).toBe(`${input.id}-desc`);
});
