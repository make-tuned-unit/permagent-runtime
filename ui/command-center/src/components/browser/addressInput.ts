/** Address-bar URLs and searches, with a persisted engine and DuckDuckGo by default. */
export const SEARCH_TEMPLATE_KEY = 'permagent.browser.searchTemplate';
export const DUCKDUCKGO_SEARCH = 'https://duckduckgo.com/?q=%s';
export const GOOGLE_SEARCH = 'https://www.google.com/search?q=%s';

export type AddressResolution = { kind: 'empty' } | { kind: 'url'; url: string };

/** Preserve existing custom engines, and default new/invalid preferences to DuckDuckGo. */
export function getSearchTemplate(): string {
  try {
    const raw = localStorage.getItem(SEARCH_TEMPLATE_KEY)?.trim();
    return raw && /^https?:\/\/.+%s/i.test(raw) ? raw : DUCKDUCKGO_SEARCH;
  } catch {
    return DUCKDUCKGO_SEARCH;
  }
}

export function resolveAddress(input: string, searchTemplate: string | null = DUCKDUCKGO_SEARCH): AddressResolution {
  const text = input.trim();
  if (!text) return { kind: 'empty' };
  if (/^https?:\/\//i.test(text)) {
    try { return { kind: 'url', url: new URL(text).href }; } catch { /* Search malformed input. */ }
  } else if (!/\s/.test(text)) {
    try {
      const url = new URL(`https://${text}`);
      const host = url.hostname;
      const ipv4 = /^\d+\.\d+\.\d+\.\d+$/.test(host);
      const local = host === 'localhost' || host.endsWith('.localhost') || ipv4 || host === '[::1]';
      const address = local || host.startsWith('[') || /^\d+\.\d+\.\d+\.\d+$/.test(host)
        || /\.(?:[a-z]{2,}|xn--[a-z0-9-]+)$/i.test(host);
      if (address && !url.username && !url.password) {
        if (local) url.protocol = 'http:';
        return { kind: 'url', url: url.href };
      }
    } catch { /* Search strings need not parse as URLs. */ }
  }
  return { kind: 'url', url: (searchTemplate || DUCKDUCKGO_SEARCH).replace('%s', encodeURIComponent(text)) };
}
