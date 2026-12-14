/** @vitest-environment jsdom
 *
 * The chat picker must not offer a model whose output the chat cannot parse
 * (image and speech models), in either the flat filter or the rendered menu.
 */
import { act } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import type { ProviderInfo } from '../../lib/store';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const { getProviderModels } = vi.hoisted(() => ({ getProviderModels: vi.fn() }));
vi.mock('../../lib/api', () => ({ api: { getProviderModels } }));
const state = vi.hoisted(() => ({ providers: [] as ProviderInfo[], loadProviders: vi.fn() }));
vi.mock('../../lib/store', () => ({ useCommandCenter: (selector: (s: typeof state) => unknown) => selector(state) }));

import { filterConfiguredModels } from './ModelPicker';
import { ProviderModelPicker } from '../settings/ProviderModelPicker';

const google: ProviderInfo = {
  name: 'google', displayName: 'Google', description: '', defaultModel: 'gemini-2.5-pro',
  knownModels: ['gemini-2.5-pro', 'gemini-2.5-flash-image', 'gemini-2.5-flash-preview-tts', 'gemini-3-pro-image-preview'],
  configKeys: [], isConfigured: true, isDefault: true, providerType: 'Builtin',
};

let root: Root; let host: HTMLDivElement;
beforeEach(() => {
  host = document.createElement('div'); document.body.appendChild(host); root = createRoot(host);
  state.providers = [google];
  getProviderModels.mockReset().mockResolvedValue(['gemini-2.5-flash', 'gpt-image-2.6-flare', 'tts-1']);
});
afterEach(() => { act(() => root.unmount()); host.remove(); });

describe('chat model picker modality filter', () => {
  it('drops image and TTS models from the flat list', () => {
    expect(filterConfiguredModels([google], '').map(m => m.model)).toEqual(['gemini-2.5-pro']);
  });

  it('never renders an image or TTS model in the menu, live or known', async () => {
    await act(async () => { root.render(<ProviderModelPicker value={{ provider: 'google', model: 'gemini-2.5-pro' }} onChange={vi.fn()} />); });
    await act(async () => { (host.querySelector('button[aria-haspopup]') as HTMLButtonElement).click(); });
    const text = document.body.textContent ?? '';
    expect(text).toContain('gemini-2.5-pro');
    expect(text).toContain('gemini-2.5-flash');
    for (const hidden of ['gemini-2.5-flash-image', 'gemini-2.5-flash-preview-tts', 'gemini-3-pro-image-preview', 'gpt-image-2.6-flare', 'tts-1']) {
      expect(text, hidden).not.toContain(hidden);
    }
  });
});
