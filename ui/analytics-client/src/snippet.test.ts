/**
 * @vitest-environment jsdom
 *
 * The first-party browser snippet served by goose-server, executed for real in
 * jsdom. It is the text coding agents paste into customer sites, so what it
 * sends and what it refuses to break are pinned here.
 */

import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import path from 'node:path';

const SNIPPET_PATH = path.resolve(
  __dirname,
  '../../../crates/goose-server/src/routes/analytics_snippet.js',
);
const RAW = fs.readFileSync(SNIPPET_PATH, 'utf8');
const SRC = RAW.replace('__PERMAGENT_COLLECT_PATH__', '/api/permagent-analytics/collect');

const ORIG_PUSH = history.pushState;
const ORIG_REPLACE = history.replaceState;

type Beacon = Record<string, unknown>;
let beacons: Beacon[] = [];
// Listeners the snippet adds to window/document outlive a test; drop them so
// an earlier load cannot answer a later test's events.
let added: [EventTarget, string, EventListenerOrEventListenerObject, unknown][] = [];
const WIN_ADD = window.addEventListener.bind(window);
const DOC_ADD = document.addEventListener.bind(document);

function stubBeacon(impl?: (url: string, body: string) => boolean) {
  Object.defineProperty(navigator, 'sendBeacon', {
    configurable: true,
    writable: true,
    value: vi.fn((url: string, body: string) => {
      if (impl) return impl(url, body);
      beacons.push(JSON.parse(body));
      return true;
    }),
  });
}

function load() {
  new Function(SRC)();
}

function defineDoc(prop: string, value: unknown) {
  Object.defineProperty(document, prop, { configurable: true, get: () => value });
}

function persisted(value: boolean) {
  const e = new Event('pageshow');
  Object.defineProperty(e, 'persisted', { value });
  return e;
}

beforeEach(() => {
  beacons = [];
  added = [];
  window.addEventListener = ((t: string, l: EventListenerOrEventListenerObject, o?: unknown) => {
    added.push([window, t, l, o]);
    WIN_ADD(t, l, o as boolean);
  }) as typeof window.addEventListener;
  document.addEventListener = ((t: string, l: EventListenerOrEventListenerObject, o?: unknown) => {
    added.push([document, t, l, o]);
    DOC_ADD(t, l, o as boolean);
  }) as typeof document.addEventListener;
  history.pushState = ORIG_PUSH;
  history.replaceState = ORIG_REPLACE;
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  delete (window as any).permagent;
  sessionStorage.clear();
  delete (document as unknown as Record<string, unknown>).referrer;
  delete (document as unknown as Record<string, unknown>).prerendering;
  Object.defineProperty(navigator, 'webdriver', { configurable: true, get: () => false });
  history.replaceState(null, '', '/');
  stubBeacon();
});

afterEach(() => {
  for (const [t, n, l, o] of added) t.removeEventListener(n, l, o as boolean);
  added = [];
  history.pushState = ORIG_PUSH;
  history.replaceState = ORIG_REPLACE;
  vi.restoreAllMocks();
});

describe('analytics snippet', () => {
  it('sends one pageview and wraps history once when loaded twice', () => {
    load();
    load();
    expect(beacons).toHaveLength(1);
    history.pushState({}, '', '/a');
    expect(beacons).toHaveLength(2);
  });

  it('does not break navigation when sending throws', () => {
    load();
    stubBeacon(() => {
      throw new Error('beacon down');
    });
    vi.stubGlobal(
      'fetch',
      vi.fn(() => {
        throw new Error('fetch down');
      }),
    );
    expect(() => history.pushState({}, '', '/next')).not.toThrow();
    expect(location.pathname).toBe('/next');
    vi.unstubAllGlobals();
  });

  it("preserves the original history method's return value", () => {
    history.pushState = (() => 'ok') as unknown as typeof history.pushState;
    load();
    expect(history.pushState({}, '', '/x') as unknown).toBe('ok');
  });

  it('sends another pageview for the same path on a bfcache restore only', () => {
    load();
    expect(beacons).toHaveLength(1);
    window.dispatchEvent(persisted(false));
    expect(beacons).toHaveLength(1);
    window.dispatchEvent(persisted(true));
    expect(beacons).toHaveLength(2);
    expect(beacons[1].p).toBe(beacons[0].p);
  });

  it('sends nothing for a prerendered page until it is activated', () => {
    defineDoc('prerendering', true);
    load();
    expect(beacons).toHaveLength(0);
    defineDoc('prerendering', false);
    document.dispatchEvent(new Event('prerenderingchange'));
    expect(beacons).toHaveLength(1);
  });

  it('drops a same-host referrer and keeps an external one without search or hash', () => {
    defineDoc('referrer', `${location.protocol}//${location.host}/somewhere?x=1`);
    load();
    expect(beacons[0].r).toBeNull();

    beacons = [];
    delete (window as unknown as Record<string, unknown>).permagent;
    history.replaceState(null, '', '/');
    defineDoc('referrer', 'https://www.google.com/search?q=x#top');
    load();
    expect(beacons[0].r).toBe('https://www.google.com/search');
  });

  it('filters the query string to the allowlist', () => {
    history.replaceState(
      null,
      '',
      '/pricing?utm_source=news&email=a%40b.com&gclid=1&token=secret&ref=x',
    );
    load();
    expect(beacons[0].p).toBe('/pricing?utm_source=news&gclid=1&ref=x');
    expect(String(beacons[0].p)).not.toContain('email');
    expect(String(beacons[0].p)).not.toContain('token');
  });

  it('sends a bare pathname when there is no query', () => {
    history.replaceState(null, '', '/about');
    load();
    expect(beacons[0].p).toBe('/about');
  });

  it('sends r and no referrer key', () => {
    defineDoc('referrer', 'https://example.org/page');
    load();
    expect('referrer' in beacons[0]).toBe(false);
    expect(beacons[0].r).toBe('https://example.org/page');
  });

  it('flags b only when navigator.webdriver is true', () => {
    load();
    expect('b' in beacons[0]).toBe(false);

    beacons = [];
    delete (window as unknown as Record<string, unknown>).permagent;
    history.replaceState(null, '', '/');
    Object.defineProperty(navigator, 'webdriver', { configurable: true, get: () => true });
    load();
    expect(beacons[0].b).toBe(1);
  });

  it('registers one click listener when autocapture is called twice', () => {
    load();
    beacons = [];
    const p = (window as unknown as { permagent: { autocapture: () => void } }).permagent;
    p.autocapture();
    p.autocapture();
    const a = document.createElement('a');
    a.href = 'https://elsewhere.example/x';
    document.body.appendChild(a);
    a.addEventListener('click', (e) => e.preventDefault());
    a.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
    expect(beacons.filter((b) => b.n === 'outbound_click')).toHaveLength(1);
    a.remove();
  });

  it('dedupes pageviews on pathname and sends the referrer only once', () => {
    defineDoc('referrer', 'https://example.org/page');
    load();
    history.pushState({}, '', '/same');
    history.pushState({}, '', '/same?x=1');
    history.pushState({}, '', '/other');
    expect(beacons).toHaveLength(3);
    expect(beacons[0].r).toBe('https://example.org/page');
    expect(beacons[1].r).toBeNull();
    expect(beacons[2].r).toBeNull();
  });

  it('is ES5 and parses', () => {
    expect(RAW).not.toContain('`');
    expect(RAW).not.toContain('=>');
    expect(RAW).not.toMatch(/\b(let|const|class)\b/);
    expect(() => new Function(SRC)).not.toThrow();
  });
});
