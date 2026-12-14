/** Tiny DOM helpers for the meetings component tests (raw React, like the other panels' tests). */
import type { ReactElement } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

export interface Mounted { container: HTMLDivElement; root: Root; unmount: () => void }

export async function mount(ui: ReactElement): Promise<Mounted> {
  const container = document.createElement('div');
  document.body.appendChild(container);
  const root = createRoot(container);
  await act(async () => { root.render(ui); });
  return { container, root, unmount: () => { act(() => root.unmount()); container.remove(); } };
}

export async function flush(times = 3): Promise<void> {
  for (let i = 0; i < times; i++) await act(async () => { await Promise.resolve(); });
}

export async function click(el: Element | null | undefined): Promise<void> {
  if (!el) throw new Error('click: no element');
  await act(async () => { el.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true })); });
}

export function byText<T extends Element = HTMLElement>(root: ParentNode, selector: string, text: string | RegExp): T | undefined {
  return [...root.querySelectorAll<T>(selector)].find(e => (typeof text === 'string' ? e.textContent?.trim() === text : text.test(e.textContent ?? '')));
}
export function byLabel<T extends Element = HTMLElement>(root: ParentNode, label: string | RegExp): T | undefined {
  return [...root.querySelectorAll<T>('[aria-label]')].find(e => {
    const l = e.getAttribute('aria-label') ?? '';
    return typeof label === 'string' ? l === label : label.test(l);
  });
}

export async function type(el: HTMLInputElement | HTMLTextAreaElement, value: string): Promise<void> {
  const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  const setter = Object.getOwnPropertyDescriptor(proto, 'value')!.set!;
  await act(async () => { setter.call(el, value); el.dispatchEvent(new Event('input', { bubbles: true })); });
}

export async function key(el: Element | Document, k: string, init: KeyboardEventInit = {}): Promise<void> {
  await act(async () => { el.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true, ...init })); });
}

export const httpError = (status: number) => Object.assign(new Error(`HTTP ${status}`), { status });
