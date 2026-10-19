import { describe, expect, it, vi } from 'vitest';

vi.mock('./api', () => ({ api: {} }));

import { SEARCH_PROVIDERS, buildSearchExtensionQuery } from './searchProviders';

describe('search provider extension query', () => {
  it('exposes only the default tool allowlist, not the whole server', async () => {
    for (const p of SEARCH_PROVIDERS) {
      expect(p.defaultAvailableTools.length).toBeGreaterThan(0);
      const q = await buildSearchExtensionQuery(p, true);
      expect(q.config.available_tools).toEqual(p.defaultAvailableTools);
    }
  });

  it('keeps the web search tool of each provider in its default set', () => {
    const byId = Object.fromEntries(SEARCH_PROVIDERS.map(p => [p.id, p.defaultAvailableTools]));
    expect(byId['brave-search']).toContain('brave_web_search');
    expect(byId['tavily']).toContain('tavily_search');
  });
});
