/**
 * @vitest-environment jsdom
 *
 * The Brain graph's key.
 *
 * The graph shipped with zero interaction hints and three entity types sharing
 * one glyph — the filter row's ■ covers projects, tools and organisations
 * because the scene draws all three as the same cube. Colour is the only thing
 * that separates them, and nothing on screen said so.
 *
 * The other half is honesty. Every link in this scene carries a travelling
 * light, always, at a speed set by the link's weight. Under the Chip doctrine
 * a pulse is a claim that something is happening right now, so a scene of
 * permanent pulses has to say out loud that it is not that.
 *
 * The key belongs to the graph, so it must not follow the user into List.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

class FakeResizeObserver {
  observe() {}
  disconnect() {}
}
(globalThis as Record<string, unknown>).ResizeObserver = FakeResizeObserver;

vi.mock('./BrainScene', () => ({
  BrainScene: vi.fn().mockImplementation(() => ({
    setData: vi.fn(),
    setSearch: vi.fn(),
    setTypeFilter: vi.fn(),
    setTimeRange: vi.fn(),
    focusSearchHit: vi.fn(),
    clearSearchFocus: vi.fn(),
    setActive: vi.fn(),
    setSelectedId: vi.fn(),
    setContentInsets: vi.fn(),
    resize: vi.fn(),
    dispose: vi.fn(),
  })),
}));

vi.mock('../mobius/Mobius', () => ({ Mobius: () => null }));

const graph = {
  self: { name: 'Agent', id: 'self' },
  entities: [{ id: 'e1', type: 'project', name: 'Acme', note: '' }],
  memories: [{
    id: 'm1', text: 'a memory', description: null, ent: [], age: 0.1, weight: 0.6,
    timestamp: '2026-08-01T00:00:00Z',
  }],
};

vi.mock('../../lib/api', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../lib/api')>();
  return {
    ...actual,
    api: {
      ...actual.api,
      searchBrain: vi.fn(),
      getBrainMemories: vi.fn(() => Promise.resolve({ memories: [], total: 0, has_more: false })),
    },
    apiFetch: vi.fn(() => Promise.resolve(graph)),
  };
});

vi.mock('../world/shared/worldEvents', () => ({ subscribeWorldEvents: () => () => {} }));

import { BrainView } from './BrainView';
import { BrainScene } from './BrainScene';
import { VIEW_MODE_KEY } from './viewMode';
import { WorkspaceVisible } from '../../lib/workspaceVisibility';
import { api, apiFetch } from '../../lib/api';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.mocked(BrainScene).mockClear();
  localStorage.clear();
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  localStorage.clear();
});

const legend = () => container.querySelector('[data-testid="canvas-legend"]');
const keyButton = () => container.querySelector<HTMLButtonElement>('[data-testid="canvas-legend-open"]');

async function mount(mode: 'graph' | 'list') {
  localStorage.setItem(VIEW_MODE_KEY, mode);
  await act(async () => root.render(<BrainView />));
}

/** Mount and open the key with its own "Key" button — it starts collapsed
 *  (QA 2026-09-25: open by default, it covered the left third of the graph). */
async function render(mode: 'graph' | 'list') {
  await mount(mode);
  if (mode === 'graph') {
    await act(async () => keyButton()!.dispatchEvent(new MouseEvent('click', { bubbles: true })));
  }
}

describe('Brain graph key', () => {
  it('starts collapsed on a first visit, behind its "Key" button', async () => {
    await mount('graph');
    expect(legend()).toBeNull();
    expect(keyButton()!.textContent).toBe('Key');
  });

  it('teaches the gestures the scene actually has', async () => {
    await render('graph');
    const text = legend()!.textContent ?? '';
    expect(text).toContain('Drag');
    expect(text).toContain('Scroll');
    expect(text).toContain('Hover a node');
    expect(text).toContain('Click a node');
  });

  it('does not offer a gesture the scene does not have', async () => {
    await render('graph');
    // There is no panning in BrainScene — only yaw/pitch and wheel-zoom — and
    // no keyboard control at all, both of which the World's key does offer.
    const text = (legend()!.textContent ?? '').toLowerCase();
    expect(text).not.toContain('right-drag');
    expect(text).not.toContain('slides the view');
    expect(text).not.toContain('arrow keys');
  });

  it('says what separates the three things that share one shape', async () => {
    await render('graph');
    const text = legend()!.textContent ?? '';
    expect(text).toContain('project');
    expect(text).toContain('tool');
    expect(text).toContain('organisation');
    expect(text).toContain('colour tells them apart');
  });

  it('admits the travelling lights are constant, not live traffic', async () => {
    await render('graph');
    const text = legend()!.textContent ?? '';
    expect(text).toContain('always on');
    expect(text).toContain('not live traffic');
  });

  it('stays on the graph — List has its own vocabulary', async () => {
    await render('list');
    expect(legend()).toBeNull();
    expect(container.querySelector('[data-testid="canvas-legend-open"]')).toBeNull();
  });

  it('exposes the selected graph/list mode to assistive technology', async () => {
    await render('list');
    const toggle = container.querySelector('[aria-label="Brain view"]')!;
    const buttons = [...toggle.querySelectorAll('button')];
    expect(buttons.find(button => button.textContent?.trim() === 'List')?.getAttribute('aria-pressed')).toBe('true');
    const graph = buttons.find(button => button.textContent?.trim() === 'Graph')!;
    await act(async () => graph.dispatchEvent(new MouseEvent('click', { bubbles: true })));
    expect(graph.getAttribute('aria-pressed')).toBe('true');
  });

  it('preserves a List search across workspace switches', async () => {
    localStorage.setItem(VIEW_MODE_KEY, 'list');
    await act(async () => root.render(<WorkspaceVisible.Provider value><BrainView /></WorkspaceVisible.Provider>));
    const search = container.querySelector<HTMLInputElement>('input[placeholder="try a name or project…"]')!;
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(search, 'Acme');
    await act(async () => search.dispatchEvent(new Event('input', { bubbles: true })));
    await act(async () => root.render(<WorkspaceVisible.Provider value={false}><BrainView /></WorkspaceVisible.Provider>));
    await act(async () => root.render(<WorkspaceVisible.Provider value><BrainView /></WorkspaceVisible.Provider>));
    expect(container.querySelector<HTMLInputElement>('input[placeholder="try a name or project…"]')?.value).toBe('Acme');
    expect(container.querySelector('[aria-label="Brain view"] button[aria-pressed="true"]')?.textContent?.trim()).toBe('List');
  });

  it('does not fetch Brain data until the visited workspace is visible', async () => {
    vi.mocked(apiFetch).mockClear();
    vi.mocked(api.getBrainMemories).mockClear();
    await act(async () => root.render(<WorkspaceVisible.Provider value={false}><BrainView /></WorkspaceVisible.Provider>));
    expect(apiFetch).not.toHaveBeenCalled();
    expect(api.getBrainMemories).not.toHaveBeenCalled();
    await act(async () => root.render(<WorkspaceVisible.Provider value><BrainView /></WorkspaceVisible.Provider>));
    expect(apiFetch).toHaveBeenCalledWith('/api/brain/graph', expect.anything());
    expect(api.getBrainMemories).toHaveBeenCalled();
  });

  it('puts Brain controls before the memory list in keyboard and reading order', async () => {
    await mount('list');
    const toggle = container.querySelector('[aria-label="Brain view"]')!;
    const list = container.querySelector('[data-testid="brain-list-content"]')!;
    expect(toggle.compareDocumentPosition(list) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it('allocates the graph only on demand and pauses/reuses it across List switches', async () => {
    await mount('list');
    expect(BrainScene).not.toHaveBeenCalled();
    const toggle = container.querySelector('[aria-label="Brain view"]')!;
    const buttons = [...toggle.querySelectorAll('button')];
    const graph = buttons.find(button => button.textContent?.trim() === 'Graph')!;
    const list = buttons.find(button => button.textContent?.trim() === 'List')!;
    await act(async () => graph.dispatchEvent(new MouseEvent('click', { bubbles: true })));
    expect(BrainScene).toHaveBeenCalledTimes(1);
    const scene = vi.mocked(BrainScene).mock.results[0].value as { setActive: ReturnType<typeof vi.fn>; setData: ReturnType<typeof vi.fn> };
    expect(scene.setData).toHaveBeenCalled();
    await act(async () => list.dispatchEvent(new MouseEvent('click', { bubbles: true })));
    expect(scene.setActive).toHaveBeenLastCalledWith(false);
    await act(async () => graph.dispatchEvent(new MouseEvent('click', { bubbles: true })));
    expect(BrainScene).toHaveBeenCalledTimes(1);
    expect(scene.setActive).toHaveBeenLastCalledWith(true);
  });

  it('keeps an explicit Graph choice after creating the scene for a settled List search', async () => {
    vi.mocked(api.searchBrain).mockResolvedValueOnce({
      results: [], total: 0, query: 'Acme', offset: 0, limit: 50,
      fts_count: 0, spectral_count: 0, dedup_count: 0,
    });
    await mount('list');
    const input = container.querySelector<HTMLInputElement>('input[placeholder="try a name or project…"]')!;
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'Acme');
    await act(async () => input.dispatchEvent(new Event('input', { bubbles: true })));
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 350)); });
    const toggle = container.querySelector('[aria-label="Brain view"]')!;
    const graph = [...toggle.querySelectorAll('button')].find(button => button.textContent?.trim() === 'Graph')!;
    await act(async () => graph.dispatchEvent(new MouseEvent('click', { bubbles: true })));
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 350)); });
    expect(graph.getAttribute('aria-pressed')).toBe('true');
  });
});


it('a failed renderer offers a usable list and a graph retry', async () => {
  vi.mocked(BrainScene).mockImplementationOnce(() => { throw new Error('WebGL unavailable'); });
  await mount('graph');
  expect(container.textContent).toContain('The graph could not start');
  const list = [...container.querySelectorAll('button')].find(b => b.textContent === 'Open memory list')!;
  await act(async () => list.click());
  expect(container.textContent).not.toContain('The graph could not start');
  expect(container.textContent).not.toContain("Your agent's memory grows here");
});
