/** @vitest-environment jsdom */
import { act } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { ProviderModelPicker } from './ProviderModelPicker';
import type { ProviderInfo } from '../../lib/store';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const { getProviderModels, refreshProviderModels } = vi.hoisted(() => ({
  getProviderModels: vi.fn(),
  refreshProviderModels: vi.fn(),
}));
vi.mock('../../lib/api', () => ({ api: { getProviderModels, refreshProviderModels } }));
const state = vi.hoisted(() => ({ providers: [] as ProviderInfo[], loadProviders: vi.fn() }));
vi.mock('../../lib/store', () => ({ useCommandCenter: (selector: (s: typeof state) => unknown) => selector(state) }));

const provider = (name: string, models: string[]): ProviderInfo => ({ name, displayName: name[0].toUpperCase() + name.slice(1), description: '', defaultModel: models[0], knownModels: models, configKeys: [], isConfigured: true, isDefault: false, providerType: 'Builtin' });
let root: Root; let host: HTMLDivElement;

beforeEach(() => {
  host = document.createElement('div'); document.body.appendChild(host); root = createRoot(host);
  state.providers = [provider('anthropic', ['known-model']), provider('openai', ['gpt-5'])];
  state.loadProviders.mockReset().mockResolvedValue(undefined);
  getProviderModels.mockReset().mockResolvedValue(['fetched-model']);
  refreshProviderModels.mockReset().mockResolvedValue({
    available: true,
    report: {
      startedAt: '2026-12-07T12:00:00Z',
      forced: true,
      pricing: 'fresh',
      providers: [
        { provider: 'anthropic', status: 'stored', discovered: 2, new: 1, unpriced: [] },
      ],
    },
  });
});
afterEach(() => { act(() => root.unmount()); host.remove(); });

describe('ProviderModelPicker', () => {
  it('shows providers first, expands one, and selects a fetched model', async () => {
    const onChange = vi.fn();
    await act(async () => { root.render(<ProviderModelPicker value={{ provider: null, model: null }} onChange={onChange} />); });
    await act(async () => { (host.querySelector('button[aria-haspopup]') as HTMLButtonElement).click(); });
    expect(document.body.textContent).toContain('Anthropic'); expect(document.body.textContent).not.toContain('known-model');
    await act(async () => { (Array.from(document.body.querySelectorAll('button')).find(b => b.textContent?.includes('Anthropic')) as HTMLButtonElement).click(); });
    expect(getProviderModels).toHaveBeenCalledWith('anthropic'); expect(document.body.textContent).toContain('fetched-model');
    await act(async () => { (Array.from(document.body.querySelectorAll('button')).find(b => b.textContent?.includes('fetched-model')) as HTMLButtonElement).click(); });
    expect(onChange).toHaveBeenCalledWith({ provider: 'anthropic', model: 'fetched-model' });
  });

  it('marks only the session action current when the other role key still names a model', async () => {
    await act(async () => {
      root.render(<ProviderModelPicker value={{ provider: 'openai', model: 'gpt-5' }}
        sessionActive onChange={vi.fn()} onUseSession={vi.fn()} />);
    });
    const trigger = host.querySelector<HTMLButtonElement>('button[aria-haspopup]')!;
    expect(trigger.textContent).toBe('Use session model');
    await act(async () => { trigger.click(); });
    const current = document.querySelectorAll('[role="menuitem"][aria-current="true"]');
    expect(current).toHaveLength(1);
    expect(current[0].textContent).toContain('Use session model');
  });

  it('offers session action and labels known models as fallback when fetch fails', async () => {
    const onUseSession = vi.fn(); getProviderModels.mockRejectedValueOnce(new Error('offline'));
    await act(async () => { root.render(<ProviderModelPicker value={{ provider: null, model: null }} onChange={vi.fn()} onUseSession={onUseSession} />); });
    await act(async () => { (host.querySelector('button[aria-haspopup]') as HTMLButtonElement).click(); });
    await act(async () => { (Array.from(document.body.querySelectorAll('button')).find(b => b.textContent?.includes('Anthropic')) as HTMLButtonElement).click(); });
    expect(document.body.textContent).toContain('known-model');
    expect(document.body.textContent).toContain('Live models unavailable');
    await act(async () => { (Array.from(document.body.querySelectorAll('button')).find(b => b.textContent?.includes('Use session model')) as HTMLButtonElement).click(); });
    expect(onUseSession).toHaveBeenCalled();
  });

  it('still offers a known model the live list dropped', async () => {
    // The user: "I also cant seem to find the latest Haiku model." The live list
    // comes back filtered through the canonical registry, and the picker used
    // to replace the provider's known models with it — so a model the app
    // fully supports became unselectable. The menu is now the union.
    state.providers = [provider('anthropic', ['claude-sonnet-5', 'claude-haiku-4-5-20251001'])];
    getProviderModels.mockResolvedValue(['claude-sonnet-5']);
    const onChange = vi.fn();
    await act(async () => { root.render(<ProviderModelPicker value={{ provider: null, model: null }} onChange={onChange} />); });
    // A sole configured provider opens expanded — there is nothing else the
    // menu could be about, so making you click it first is pure friction.
    await act(async () => { (host.querySelector('button[aria-haspopup]') as HTMLButtonElement).click(); });
    expect(document.body.textContent).toContain('claude-haiku-4-5-20251001');
    // And it reads as a name, not a serial number.
    expect(document.body.textContent).toContain('Claude Haiku 4.5');
    const row = Array.from(document.body.querySelectorAll('button')).find(b => b.textContent?.includes('claude-haiku-4-5-20251001')) as HTMLButtonElement;
    await act(async () => { row.click(); });
    expect(onChange).toHaveBeenCalledWith({ provider: 'anthropic', model: 'claude-haiku-4-5-20251001' });
  });

  it('opens on the provider already in use, so the current model is in view', async () => {
    state.providers = [provider('anthropic', ['claude-sonnet-5']), provider('openai', ['gpt-5'])];
    await act(async () => { root.render(<ProviderModelPicker value={{ provider: 'anthropic', model: 'claude-sonnet-5' }} onChange={vi.fn()} />); });
    await act(async () => { (host.querySelector('button[aria-haspopup]') as HTMLButtonElement).click(); });
    expect(document.body.textContent).toContain('claude-sonnet-5');
  });

  it('Update button refreshes configured APIs, reloads providers, and re-fetches expanded provider models', async () => {
    getProviderModels
      .mockResolvedValueOnce(['claude-sonnet-5'])
      .mockResolvedValueOnce(['claude-sonnet-5', 'claude-fable-5-2']);
    await act(async () => { root.render(<ProviderModelPicker value={{ provider: 'anthropic', model: 'claude-sonnet-5' }} onChange={vi.fn()} />); });
    await act(async () => { (host.querySelector('button[aria-haspopup]') as HTMLButtonElement).click(); });
    expect(getProviderModels).toHaveBeenCalledTimes(1);

    const btn = document.body.querySelector('[data-testid="provider-model-picker-update"]') as HTMLButtonElement;
    expect(btn).toBeTruthy();
    await act(async () => { btn.click(); });

    expect(refreshProviderModels).toHaveBeenCalledTimes(1);
    expect(state.loadProviders).toHaveBeenCalledTimes(1);
    expect(getProviderModels).toHaveBeenCalledTimes(2);
    expect(document.body.textContent).toContain('claude-fable-5-2');
    expect(document.body.querySelector('[data-testid="provider-model-picker-update-status"]')?.textContent)
      .toBe('Added 1 new model from 1 API.');
  });
});

describe('vendor grouping', () => {
  it('nests a custom entry under its vendor and still selects the exact provider id', async () => {
    state.providers = [
      { ...provider('custom_anthropic_haiku55', ['claude-haiku-5-5']), displayName: 'Anthropic - Haiku 5.5', vendor: 'anthropic', isCustom: true, providerType: 'Custom' },
      { ...provider('anthropic', ['claude-sonnet-5']), displayName: 'Anthropic', vendor: 'anthropic' },
      { ...provider('openai', ['gpt-5']), displayName: 'OpenAI', vendor: 'openai' },
    ];
    getProviderModels.mockImplementation(async (name: string) => (name === 'custom_anthropic_haiku55' ? ['claude-haiku-5-5'] : ['claude-sonnet-5']));
    const onChange = vi.fn();
    await act(async () => { root.render(<ProviderModelPicker value={{ provider: null, model: null }} onChange={onChange} />); });
    await act(async () => { (host.querySelector('button[aria-haspopup]') as HTMLButtonElement).click(); });
    // One Anthropic group holds both, native first; OpenAI is a separate group.
    const groups = Array.from(document.body.querySelectorAll('[role="group"]'));
    expect(groups.map(g => g.getAttribute('aria-label'))).toEqual(['Anthropic']);
    const headers = Array.from(groups[0].querySelectorAll('button[aria-expanded]')).map(b => b.textContent ?? '');
    expect(headers[0]).toContain('Anthropic');
    expect(headers[0]).not.toContain('custom');
    expect(headers[1]).toContain('Haiku 5.5');
    expect(headers[1]).toContain('custom');
    // Expanding the nested entry and choosing its model posts the exact id.
    await act(async () => { (groups[0].querySelectorAll('button[aria-expanded]')[1] as HTMLButtonElement).click(); });
    const row = Array.from(document.body.querySelectorAll('button')).find(b => b.textContent?.includes('claude-haiku-5-5')) as HTMLButtonElement;
    await act(async () => { row.click(); });
    expect(onChange).toHaveBeenCalledWith({ provider: 'custom_anthropic_haiku55', model: 'claude-haiku-5-5' });
  });

  it('keeps one section per provider when the daemon sends no vendor', async () => {
    state.providers = [provider('anthropic', ['a']), provider('custom_anthropic_haiku55', ['b'])];
    await act(async () => { root.render(<ProviderModelPicker value={{ provider: null, model: null }} onChange={vi.fn()} />); });
    await act(async () => { (host.querySelector('button[aria-haspopup]') as HTMLButtonElement).click(); });
    expect(document.body.querySelectorAll('[role="group"]')).toHaveLength(0);
    expect(document.body.querySelectorAll('button[aria-expanded]:not([aria-haspopup])')).toHaveLength(2);
  });
});

describe('the menu stays on screen', () => {
  const rectFor = (top: number) => ({
    x: 100, y: top, width: 220, height: 32,
    top, bottom: top + 32, left: 100, right: 320,
    toJSON: () => ({}),
  }) as DOMRect;

  async function openAt(top: number) {
    Object.defineProperty(window, 'innerHeight', { value: 800, configurable: true });
    Object.defineProperty(window, 'innerWidth', { value: 1200, configurable: true });
    const spy = vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect')
      .mockImplementation(function (this: HTMLElement) {
        return this.matches('button[aria-haspopup]') ? rectFor(top) : rectFor(0);
      });
    await act(async () => { root.render(<ProviderModelPicker value={{ provider: null, model: null }} onChange={vi.fn()} />); });
    await act(async () => { (host.querySelector('button[aria-haspopup]') as HTMLButtonElement).click(); });
    const panel = document.querySelector('[role="dialog"]') as HTMLElement;
    spy.mockRestore();
    return panel;
  }

  it('opens downward when there is room', async () => {
    const panel = await openAt(100);
    expect(panel.style.top).toBe('138px');
    expect(panel.style.bottom).toBe('');
  });

  it('flips above the trigger when the fold would cut it off', async () => {
    // The Harness row is the lowest of the three in Settings, and this is
    // where the user could not see its models: the menu opened past the bottom
    // of the window. Anchored from the bottom, it opens upward instead.
    const panel = await openAt(760);
    expect(panel.style.bottom).toBe('46px');
    expect(panel.style.top).toBe('');
  });

  it('never asks for more height than the screen has', async () => {
    const panel = await openAt(700);
    const maxHeight = Number.parseInt(panel.style.maxHeight, 10);
    expect(maxHeight).toBeGreaterThan(0);
    expect(maxHeight).toBeLessThanOrEqual(800);
  });
});
