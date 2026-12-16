// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { DeferredMarkdown, needsMarkdown } from './DeferredMarkdown';

vi.mock('../../hooks/useBrowserNavigate', () => ({ useBrowserNavigate: () => vi.fn() }));

let host: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  host = document.createElement('div');
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  vi.unstubAllGlobals();
});

it('renders plain paragraphs synchronously and recognizes GFM, escapes and voice directions', () => {
  act(() => root.render(<DeferredMarkdown content="Ready for Friday." />));
  expect(host.querySelector('p')?.textContent).toBe('Ready for Friday.');
  expect(needsMarkdown('Ready for Friday.')).toBe(false);
  for (const body of ['# Heading', '1. step', '- list', 'www.example.org', 'user@example.org', 'https://example.org',
    '**bold**', '    indent', '~~deleted~~', '&copy;', '\\*escaped', '[warm] hello', 'one\ntwo']) {
    expect(needsMarkdown(body), body).toBe(true);
  }
});

it('hydrates rich text, preserving links and stripping delivery tags', async () => {
  await act(async () => {
    root.render(<DeferredMarkdown content="[warm] **hello** www.example.org" />);
    await import('./MarkdownContent');
  });
  expect(host.querySelector('strong')?.textContent).toBe('hello');
  expect(host.querySelector('a')?.textContent).toBe('www.example.org');
  expect(host.textContent).not.toContain('warm');
});

it('leaves readable, inert text on a failed chunk download', async () => {
  vi.resetModules();
  vi.doMock('./MarkdownContent', () => { throw new Error('unavailable'); });
  try {
    const { DeferredMarkdown: Offline } = await import('./DeferredMarkdown');
    await act(async () => {
      root.render(<Offline content={'[pause] <img src="https://example.org/test"> [link](https://example.org)'} />);
    });
    expect(host.textContent).toContain('<img');
    expect(host.textContent).not.toContain('[pause]');
    expect(host.querySelector('img, a')).toBeNull();
  } finally {
    vi.doUnmock('./MarkdownContent');
  }
});
