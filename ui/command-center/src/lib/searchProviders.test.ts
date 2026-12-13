import { beforeEach, describe, expect, it, vi } from 'vitest';

const h = vi.hoisted(() => ({
  readConfig: vi.fn(),
  upsertConfig: vi.fn(),
  addExtension: vi.fn(),
}));
vi.mock('./api', () => ({ api: h }));

import {
  ALWAYS_SEND_EXTENSIONS_KEY,
  SEARCH_PROVIDERS,
  saveAndEnableSearchProvider,
  setSearchProviderAlwaysSend,
} from './searchProviders';

const p = SEARCH_PROVIDERS[0];

beforeEach(() => {
  h.readConfig.mockReset();
  h.upsertConfig.mockReset().mockResolvedValue(undefined);
  h.addExtension.mockReset().mockResolvedValue('ok');
});

describe('search provider always-send registration', () => {
  it('adds the provider extension name and keeps other entries', async () => {
    h.readConfig.mockResolvedValue(['Other Server']);
    await setSearchProviderAlwaysSend(p, true);
    expect(h.upsertConfig).toHaveBeenCalledWith(ALWAYS_SEND_EXTENSIONS_KEY, ['Other Server', p.displayName]);
  });

  it('starts a list when the key is unset (bare null)', async () => {
    h.readConfig.mockResolvedValue(null);
    await setSearchProviderAlwaysSend(p, true);
    expect(h.upsertConfig).toHaveBeenCalledWith(ALWAYS_SEND_EXTENSIONS_KEY, [p.displayName]);
  });

  it('does not write when the name is already present', async () => {
    h.readConfig.mockResolvedValue([p.displayName]);
    await setSearchProviderAlwaysSend(p, true);
    expect(h.upsertConfig).not.toHaveBeenCalled();
  });

  it('removes only this provider when disabled', async () => {
    h.readConfig.mockResolvedValue(['Other Server', p.displayName]);
    await setSearchProviderAlwaysSend(p, false);
    expect(h.upsertConfig).toHaveBeenCalledWith(ALWAYS_SEND_EXTENSIONS_KEY, ['Other Server']);
  });

  it('is best effort: a failing write never rejects', async () => {
    h.readConfig.mockRejectedValue(new Error('down'));
    await expect(setSearchProviderAlwaysSend(p, true)).resolves.toBeUndefined();
  });

  it('connecting a provider registers it as always-send', async () => {
    h.readConfig.mockResolvedValue([]);
    h.upsertConfig.mockResolvedValue(undefined);
    await saveAndEnableSearchProvider(p, 'key');
    expect(h.upsertConfig).toHaveBeenCalledWith(ALWAYS_SEND_EXTENSIONS_KEY, [p.displayName]);
    expect(h.addExtension).toHaveBeenCalled();
  });
});
