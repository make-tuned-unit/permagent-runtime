/** @vitest-environment jsdom */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';
import { api } from '../../lib/api';
import type { ProviderInfo } from '../../lib/store';
import { filterConfiguredModels, ModelPicker } from './ModelPicker';

const state = vi.hoisted(() => ({
  providers: [] as ProviderInfo[],
  currentModel: 'claude-opus-4-6',
  loadProviders: vi.fn(),
  setDefaultProvider: vi.fn(),
  setChatRoute: vi.fn(),
  chatResolvedRoute: null as null | { provider: string; model: string; source: string },
}));

vi.mock('../../lib/store', () => {
  const useCommandCenter = Object.assign(
    (selector: (value: typeof state) => unknown) => selector(state),
    { getState: () => state },
  );
  return { useCommandCenter };
});

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

function provider(partial: Partial<ProviderInfo> & Pick<ProviderInfo, 'name' | 'knownModels'>): ProviderInfo {
  return {
    displayName: partial.displayName ?? partial.name,
    description: '',
    defaultModel: partial.knownModels[0] ?? '',
    configKeys: [],
    isConfigured: true,
    isDefault: false,
    providerType: 'Builtin',
    ...partial,
  };
}

describe('filterConfiguredModels', () => {
  const providers = [
    provider({ name: 'anthropic', displayName: 'Anthropic', knownModels: ['claude-opus-4-6', 'claude-haiku-4-5'] }),
    provider({ name: 'openai', displayName: 'OpenAI', knownModels: ['gpt-5.4'] }),
  ];

  it('empty query shows all models', () => {
    expect(filterConfiguredModels(providers, '').map(m => m.model)).toEqual([
      'claude-opus-4-6',
      'claude-haiku-4-5',
      'gpt-5.4',
    ]);
  });

  it('lists a custom entry right after its vendor, tagged with the vendor and the exact id', () => {
    const grouped = [
      provider({ name: 'custom_anthropic_haiku55', displayName: 'Anthropic - Haiku 5.5', knownModels: ['claude-haiku-5-5'], vendor: 'anthropic', isCustom: true }),
      provider({ name: 'openai', displayName: 'OpenAI', knownModels: ['gpt-5.4'], vendor: 'openai' }),
      provider({ name: 'anthropic', displayName: 'Anthropic', knownModels: ['claude-opus-4-6'], vendor: 'anthropic' }),
    ];
    const out = filterConfiguredModels(grouped, '');
    expect(out.map(m => m.model)).toEqual(['claude-opus-4-6', 'claude-haiku-5-5', 'gpt-5.4']);
    expect(out[1]).toMatchObject({ providerName: 'custom_anthropic_haiku55', vendor: 'anthropic', isCustom: true });
    expect(out[0]).toMatchObject({ providerName: 'anthropic', vendor: 'anthropic', isCustom: false });
  });

  it('filter haiku hides opus', () => {
    const hit = filterConfiguredModels(providers, 'haiku');
    expect(hit.map(m => m.model)).toEqual(['claude-haiku-4-5']);
    expect(hit.some(m => m.model.includes('opus'))).toBe(false);
  });
});

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  state.providers = [
    provider({
      name: 'anthropic',
      displayName: 'Anthropic',
      knownModels: ['claude-opus-4-6', 'claude-haiku-4-5'],
      isDefault: true,
    }),
  ];
  state.loadProviders.mockReset();
  state.setDefaultProvider.mockReset();
  state.setChatRoute.mockReset().mockResolvedValue(true);
  state.chatResolvedRoute = null;
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

const open = async () => {
  await act(async () => { root.render(<ModelPicker />); });
  await act(async () => { (container.querySelector('button[aria-haspopup="listbox"]') as HTMLButtonElement).click(); });
};
const type = async (text: string) => {
  const input = document.body.querySelector('input') as HTMLInputElement;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set?.call(input, text);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
};
const key = async (k: string) => {
  const input = document.body.querySelector('input') as HTMLInputElement;
  await act(async () => { input.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true })); });
};
const optionLabels = () => Array.from(document.body.querySelectorAll('[role="option"]')).map(o => o.textContent ?? '');

describe('ModelPicker', () => {
  beforeEach(() => {
    state.providers = [
      provider({ name: 'openai', displayName: 'OpenAI', knownModels: ['gpt-5.4'], vendor: 'openai' }),
      provider({
        name: 'custom_anthropic_haiku55', displayName: 'Anthropic - Haiku 5.5', knownModels: ['claude-haiku-5-5', 'claude-sonnet-5-5'],
        vendor: 'anthropic', isCustom: true, isDefault: true,
        modelPrices: { 'claude-haiku-5-5': { input: 0.5, output: 2.5, upperBound: true } },
      }),
      provider({ name: 'lmstudio', displayName: 'LM Studio', knownModels: [], vendor: 'lmstudio', local: true }),
    ];
    state.currentModel = 'claude-sonnet-5-5';
  });

  it('shows the model and vendor on the trigger, never the provider name', async () => {
    await open();
    const trigger = container.querySelector('button[aria-haspopup="listbox"]')!.textContent!;
    expect(trigger).toContain('Claude Sonnet 5.5');
    expect(trigger).toContain('Anthropic');
    expect(trigger).not.toContain('Haiku 5.5 ');
    expect(trigger).not.toContain('custom_anthropic_haiku55');
  });

  it('is one flat listbox: Anthropic once, no raw ids, empty providers last', async () => {
    await open();
    const text = document.body.querySelector('[role="dialog"]')!.textContent ?? '';
    expect(text.match(/Anthropic/g)?.length ?? 0).toBe(1); // one vendor heading, not repeated
    const groups = Array.from(document.body.querySelectorAll('[role="group"]')).map(g => g.getAttribute('aria-label'));
    expect(groups).toEqual(['In use', 'Anthropic', 'OpenAI', 'Not available']);
    expect(text).not.toContain('claude-sonnet-5-5');
    expect(text).not.toContain('custom_anthropic_haiku55');
    expect(text).toContain('LM Studio');
    expect(text).toContain('Fast \u00b7 up to $0.50 / $2.50 per M tokens');
    expect(text).not.toContain('no price yet');
  });

  it('switches instantly: one click writes the chat route and updates the trigger at once', async () => {
    state.setChatRoute.mockImplementation(async (provider: string, model: string) => {
      state.chatResolvedRoute = { provider, model, source: 'configured' };
      return true;
    });
    await open();
    const row = Array.from(document.body.querySelectorAll('[role="option"]')).find(o => o.textContent!.includes('GPT 5.4'))!;
    await act(async () => { (row as HTMLElement).click(); });
    expect(state.setChatRoute).toHaveBeenCalledWith('openai', 'gpt-5.4');
    expect(state.setDefaultProvider).not.toHaveBeenCalled();
    expect(document.body.querySelector('[role="dialog"]')).toBeNull();
    await act(async () => { root.render(<ModelPicker />); });
    expect(container.querySelector('button[aria-haspopup="listbox"]')!.textContent).toContain('GPT 5.4');
  });

  it('keyboard: arrows move, Enter selects, Escape returns focus to the trigger', async () => {
    await open();
    const labels = optionLabels();
    expect(labels.length).toBeGreaterThan(2);
    await key('ArrowDown');
    const input = document.body.querySelector('input') as HTMLInputElement;
    const activeId = input.getAttribute('aria-activedescendant')!;
    expect(document.getElementById(activeId)).toBeTruthy();
    await key('End');
    await key('Enter');
    expect(state.setChatRoute).toHaveBeenCalledTimes(1);
    await open();
    await key('Escape');
    expect(document.body.querySelector('[role="dialog"]')).toBeNull();
    expect(document.activeElement).toBe(container.querySelector('button[aria-haspopup="listbox"]'));
  });

  it('scrolls the keyboard cursor even when the highlighted option is not selected, including after filtering', async () => {
    const scrolled = vi.fn();
    Element.prototype.scrollIntoView = scrolled;
    await open();
    await type('claude');
    await key('End');
    const row = document.body.querySelector('#chat-model-listbox [data-cursor="true"]');
    expect(row).toBeTruthy();
    expect(row?.getAttribute('aria-selected')).toBe('false');
    expect(scrolled).toHaveBeenCalled();
  });

  it('clamps panel width to 8px window gutters and keeps 380px on roomy windows', async () => {
    const originalWidth = window.innerWidth;
    Object.defineProperty(window, 'innerWidth', { configurable: true, value: 360 });
    await open();
    const panel = document.body.querySelector('[role="dialog"]') as HTMLElement;
    expect(panel.style.width).toBe('344px');
    expect(panel.style.left).toBe('8px');
    await act(async () => { (container.querySelector('button[aria-haspopup="listbox"]') as HTMLButtonElement).click(); });
    Object.defineProperty(window, 'innerWidth', { configurable: true, value: 900 });
    await open();
    expect((document.body.querySelector('[role="dialog"]') as HTMLElement).style.width).toBe('380px');
    Object.defineProperty(window, 'innerWidth', { configurable: true, value: originalWidth });
  });

  it('keeps the empty filtered list without an active descendant', async () => {
    await open();
    await type('no such model');
    expect(document.body.querySelector('[role="status"]')?.textContent).toContain('No models match');
    expect((document.body.querySelector('input') as HTMLInputElement).getAttribute('aria-activedescendant')).toBeNull();
  });

  it('search narrows rows and names the failure in words, not ids', async () => {
    await open();
    await type('gpt');
    expect(optionLabels().join('|')).toContain('GPT 5.4');
    expect(optionLabels().join('|')).not.toContain('Haiku');
    state.setChatRoute.mockResolvedValue(false);
    await act(async () => { (document.body.querySelector('[role="option"]') as HTMLElement).click(); });
    expect(container.querySelector('[role="alert"]')!.textContent).toMatch(/Couldn't switch to GPT 5\.4\. Still using Claude Sonnet 5\.5\./);
  });

  it('Update button checks configured APIs, reloads providers, and reports new models', async () => {
    const refreshSpy = vi.spyOn(api, 'refreshProviderModels').mockResolvedValueOnce({
      available: true,
      report: {
        startedAt: '2026-12-07T12:00:00Z',
        forced: true,
        pricing: 'fresh',
        providers: [
          { provider: 'openai', status: 'stored', discovered: 5, new: 2, unpriced: [] },
          { provider: 'anthropic', status: 'stored', discovered: 4, new: 0, unpriced: [] },
        ],
      },
    });
    state.loadProviders.mockResolvedValueOnce(undefined);
    await open();

    const btn = document.body.querySelector('[data-testid="model-picker-update"]') as HTMLButtonElement;
    expect(btn).toBeTruthy();
    expect(btn.textContent).toContain('Update');

    await act(async () => { btn.click(); });
    expect(refreshSpy).toHaveBeenCalledTimes(1);
    expect(state.loadProviders).toHaveBeenCalledTimes(1);
    expect(document.body.querySelector('[data-testid="model-picker-update-status"]')?.textContent)
      .toBe('Added 2 new models from 2 APIs.');
    // Popover stays open so the user can pick from the newly refreshed list.
    expect(document.body.querySelector('[role="dialog"]')).toBeTruthy();
    refreshSpy.mockRestore();
  });

  it('Update button handles 409 busy and network errors gracefully', async () => {
    const refreshSpy = vi.spyOn(api, 'refreshProviderModels')
      .mockResolvedValueOnce({ available: true, busy: true })
      .mockRejectedValueOnce(new Error('offline'));
    await open();

    const btn = document.body.querySelector('[data-testid="model-picker-update"]') as HTMLButtonElement;
    await act(async () => { btn.click(); });
    expect(state.loadProviders).not.toHaveBeenCalled();
    expect(document.body.querySelector('[data-testid="model-picker-update-status"]')?.textContent)
      .toBe('Already checking configured APIs…');

    await act(async () => { btn.click(); });
    expect(document.body.querySelector('[data-testid="model-picker-update-status"]')?.textContent)
      .toBe("Couldn't check configured APIs.");
    refreshSpy.mockRestore();
  });
});
