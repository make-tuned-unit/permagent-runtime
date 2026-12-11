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

/** The snippet as Permagent serves it: collect path and per-site opt-ins baked in. */
function src(options = ''): string {
  return RAW.replace('__PERMAGENT_COLLECT_PATH__', '/api/permagent-analytics/collect').replace(
    '__PERMAGENT_OPTIONS__',
    options,
  );
}
const SRC = src();

const ORIG_PUSH = history.pushState;
const ORIG_REPLACE = history.replaceState;

type Beacon = Record<string, unknown> & { d?: Record<string, unknown> | null };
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

function load(options = '') {
  new Function(options ? src(options) : SRC)();
}

type Permagent = {
  v: number;
  event: (name: string, props?: Record<string, unknown>) => void;
  autocapture: () => void;
  identify: (id: unknown) => boolean;
};
function pa(): Permagent {
  return (window as unknown as { permagent: Permagent }).permagent;
}

function defineDoc(prop: string, value: unknown) {
  Object.defineProperty(document, prop, { configurable: true, get: () => value });
}

function defineWin(prop: string, value: unknown) {
  Object.defineProperty(window, prop, { configurable: true, writable: true, value });
}

function persisted(value: boolean) {
  const e = new Event('pageshow');
  Object.defineProperty(e, 'persisted', { value });
  return e;
}

const named = (n: string) => beacons.filter((b) => b.n === n);
const pageviews = () => beacons.filter((b) => b.k === 'pv');

function hideTab() {
  defineDoc('visibilityState', 'hidden');
  document.dispatchEvent(new Event('visibilitychange'));
}

function click(el: Element, x = 10, y = 10) {
  el.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, clientX: x, clientY: y }));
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
  defineDoc('visibilityState', 'visible');
  defineWin('innerWidth', 1024);
  Object.defineProperty(navigator, 'webdriver', { configurable: true, get: () => false });
  history.replaceState(null, '', '/');
  document.body.innerHTML = '';
  stubBeacon();
});

afterEach(() => {
  for (const [t, n, l, o] of added) t.removeEventListener(n, l, o as boolean);
  added = [];
  history.pushState = ORIG_PUSH;
  history.replaceState = ORIG_REPLACE;
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe('analytics snippet', () => {
  it('sends one pageview and wraps history once when loaded twice', () => {
    load();
    load();
    expect(beacons).toHaveLength(1);
    history.pushState({}, '', '/a');
    expect(pageviews()).toHaveLength(2);
  });

  it('is version 3', () => {
    load();
    expect(pa().v).toBe(3);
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
    expect(() => window.dispatchEvent(new Event('pagehide'))).not.toThrow();
  });

  it("preserves the original history method's return value", () => {
    history.pushState = (() => 'ok') as unknown as typeof history.pushState;
    load();
    expect(history.pushState({}, '', '/x') as unknown).toBe('ok');
  });

  it('sends another pageview for the same path on a bfcache restore only', () => {
    load();
    expect(pageviews()).toHaveLength(1);
    window.dispatchEvent(persisted(false));
    expect(pageviews()).toHaveLength(1);
    window.dispatchEvent(persisted(true));
    expect(pageviews()).toHaveLength(2);
    expect(pageviews()[1].p).toBe(pageviews()[0].p);
  });

  it('sends nothing for a prerendered page until it is activated', () => {
    defineDoc('prerendering', true);
    load();
    expect(beacons).toHaveLength(0);
    window.dispatchEvent(new Event('pagehide'));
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
    pa().autocapture();
    pa().autocapture();
    const a = document.createElement('a');
    a.href = 'https://elsewhere.example/x';
    document.body.appendChild(a);
    a.addEventListener('click', (e) => e.preventDefault());
    a.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
    expect(named('outbound_click')).toHaveLength(1);
    a.remove();
  });

  it('dedupes pageviews on pathname and sends the referrer only once', () => {
    defineDoc('referrer', 'https://example.org/page');
    load();
    history.pushState({}, '', '/same');
    history.pushState({}, '', '/same?x=1');
    history.pushState({}, '', '/other');
    const pvs = pageviews();
    expect(pvs).toHaveLength(3);
    expect(pvs[0].r).toBe('https://example.org/page');
    expect(pvs[1].r).toBeNull();
    expect(pvs[2].r).toBeNull();
  });

  it('is ES5 and parses', () => {
    expect(RAW).not.toContain('`');
    expect(RAW).not.toContain('=>');
    expect(RAW).not.toMatch(/\b(let|const|class)\b/);
    expect(() => new Function(SRC)).not.toThrow();
    expect(() => new Function(src('frustration,identify'))).not.toThrow();
  });
});

describe('snippet v3: viewport', () => {
  it('tags each pageview with a bucketed viewport width, never the exact size', () => {
    for (const [width, bucket] of [
      [300, 360],
      [390, 360],
      [800, 768],
      [1100, 1024],
      [1440, 1440],
      [2560, 1440],
    ] as const) {
      beacons = [];
      delete (window as unknown as Record<string, unknown>).permagent;
      defineWin('innerWidth', width);
      load();
      expect(beacons[0].k).toBe('pv');
      expect(beacons[0].d).toEqual({ vw: bucket });
    }
  });
});

describe('snippet v3: engagement', () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ['Date', 'setTimeout', 'clearTimeout'] });
    vi.setSystemTime(new Date('2026-11-09T12:00:00Z'));
  });

  it('sends one engagement event per page on pagehide with active time and max scroll', () => {
    Object.defineProperty(document.documentElement, 'scrollHeight', { configurable: true, value: 2000 });
    defineWin('innerHeight', 800);
    defineWin('pageYOffset', 0);
    load();
    vi.advanceTimersByTime(5_000);
    defineWin('pageYOffset', 700);
    window.dispatchEvent(new Event('scroll'));
    defineWin('pageYOffset', 100); // scrolling back up keeps the max
    window.dispatchEvent(new Event('scroll'));
    window.dispatchEvent(new Event('pagehide'));
    hideTab();
    const e = named('engagement');
    expect(e).toHaveLength(1);
    expect(e[0].k).toBe('ev');
    expect(e[0].p).toBe('/');
    expect(e[0].d).toEqual({ active_ms: 5000, scroll: 75 });
    delete (document.documentElement as unknown as Record<string, unknown>).scrollHeight;
  });

  it('caps active time at 30 minutes', () => {
    load();
    vi.advanceTimersByTime(45 * 60_000);
    hideTab();
    expect(named('engagement')[0].d?.active_ms).toBe(1_800_000);
  });

  it('counts only visible time for a tab opened in the background', () => {
    defineDoc('visibilityState', 'hidden');
    load();
    vi.advanceTimersByTime(3_000);
    defineDoc('visibilityState', 'visible');
    document.dispatchEvent(new Event('visibilitychange'));
    vi.advanceTimersByTime(1_000);
    hideTab();
    expect(named('engagement')[0].d?.active_ms).toBe(1000);
  });

  it("sends the page's engagement under its own path when an SPA navigates away", () => {
    load();
    vi.advanceTimersByTime(2_000);
    history.pushState({}, '', '/next');
    const e = named('engagement');
    expect(e).toHaveLength(1);
    expect(e[0].p).toBe('/');
    expect(e[0].d?.active_ms).toBe(2000);
    // The engagement is sent before the new page's pageview.
    expect(beacons.map((b) => b.n ?? b.k)).toEqual(['pv', 'engagement', 'pv']);
    history.replaceState({}, '', '/next'); // same path: no page change, no engagement
    expect(named('engagement')).toHaveLength(1);
  });
});

describe('snippet v3: Core Web Vitals', () => {
  type Entry = Record<string, unknown>;
  let observers: Record<string, (entries: Entry[]) => void>;

  function stubObserver(types = ['largest-contentful-paint', 'layout-shift', 'event']) {
    observers = {};
    class FakeObserver {
      static supportedEntryTypes = types;
      cb: (list: { getEntries: () => Entry[] }) => void;
      constructor(cb: (list: { getEntries: () => Entry[] }) => void) {
        this.cb = cb;
      }
      observe(opts: { type: string; buffered?: boolean }) {
        expect(opts.buffered).toBe(true);
        observers[opts.type] = (entries) => this.cb({ getEntries: () => entries });
      }
    }
    vi.stubGlobal('PerformanceObserver', FakeObserver);
  }

  function feed() {
    observers['largest-contentful-paint']([{ startTime: 1200 }, { startTime: 2400.4 }]);
    observers['layout-shift']([
      { value: 0.05, startTime: 100, hadRecentInput: false },
      { value: 0.04, startTime: 500, hadRecentInput: false }, // same burst: 0.09
      { value: 5, startTime: 900, hadRecentInput: true }, // after input: ignored
      { value: 0.2, startTime: 7000, hadRecentInput: false }, // new burst: 0.2
    ]);
    observers.event([
      { interactionId: 1, duration: 80 },
      { interactionId: 1, duration: 120 }, // same interaction: its worst entry
      { interactionId: 2, duration: 304 },
      { interactionId: 0, duration: 900 }, // not an interaction
    ]);
  }

  it('sends one web_vitals event with LCP, INP and CLS at the first hide', () => {
    stubObserver();
    load();
    feed();
    window.dispatchEvent(new Event('pagehide'));
    hideTab();
    const v = named('web_vitals');
    expect(v).toHaveLength(1);
    expect(v[0].k).toBe('ev');
    expect(v[0].p).toBe('/');
    expect(v[0].d).toEqual({ lcp: 2400, inp: 304, cls: 0.2 });
  });

  it('attributes the vitals to the page the document loaded on, not a later SPA route', () => {
    stubObserver();
    load();
    feed();
    history.pushState({}, '', '/later');
    hideTab();
    expect(named('web_vitals')[0].p).toBe('/');
  });

  it('omits what the browser cannot measure and sends nothing without PerformanceObserver', () => {
    stubObserver(['largest-contentful-paint']);
    load();
    observers['largest-contentful-paint']([{ startTime: 900 }]);
    hideTab();
    expect(named('web_vitals')[0].d).toEqual({ lcp: 900 });

    beacons = [];
    delete (window as unknown as Record<string, unknown>).permagent;
    vi.stubGlobal('PerformanceObserver', undefined);
    defineDoc('visibilityState', 'visible');
    load();
    hideTab();
    expect(named('web_vitals')).toHaveLength(0);
    expect(named('engagement')).toHaveLength(1);
  });
});

describe('snippet v3: JS errors', () => {
  function fail(message: string, filename = 'https://site.test/static/app.js?v=1', lineno = 42) {
    window.dispatchEvent(new ErrorEvent('error', { message, filename, lineno }));
  }

  it('sends scrubbed js_error events: no URLs, emails or number runs, 120 chars at most', () => {
    load();
    fail(
      'Failed for jane.doe@example.com at https://api.example.com/v1/users/12345?token=abc, call 555-123-4567 or 4111 1111 1111 1111 ' +
        'x'.repeat(200),
    );
    const [e] = named('js_error');
    const msg = String(e.d?.msg);
    expect(msg).not.toContain('@');
    expect(msg).not.toContain('example.com');
    expect(msg).not.toContain('token');
    expect(msg).not.toMatch(/\d{3}/);
    expect(msg).toContain('<email>');
    expect(msg).toContain('<url>');
    expect(msg.length).toBeLessThanOrEqual(120);
    expect(e.d?.file).toBe('app.js');
    expect(e.d?.line).toBe(42);
    expect(e.p).toBe('/');
  });

  it('sends at most 3 per page, and the next page gets its own 3', () => {
    load();
    for (let i = 0; i < 5; i++) fail(`boom ${i}`);
    expect(named('js_error')).toHaveLength(3);
    history.pushState({}, '', '/next');
    fail('again');
    expect(named('js_error')).toHaveLength(4);
    expect(named('js_error')[3].p).toBe('/next');
  });

  it('reports unhandled rejections and names inline scripts without their URL', () => {
    load();
    const rejection = new Event('unhandledrejection');
    Object.defineProperty(rejection, 'reason', { value: new Error('order 98765 not found') });
    window.dispatchEvent(rejection);
    fail('inline boom', `${location.origin}/account/12345678?x=1`, 3);
    const [r, inline] = named('js_error');
    expect(r.d).toEqual({ msg: 'order # not found', file: 'promise', line: 0 });
    expect(inline.d?.file).toBe('#');
    fail('inline again', `${location.origin}/`, 3);
    expect(named('js_error')[2].d?.file).toBe('inline');
  });
});

describe('snippet v3: rage and dead clicks (opt-in)', () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ['Date', 'setTimeout', 'clearTimeout'] });
    vi.setSystemTime(new Date('2026-11-09T12:00:00Z'));
  });

  function target(html: string): Element {
    document.body.innerHTML = html;
    return document.body.firstElementChild as Element;
  }

  it('sends neither by default, even with autocapture on', async () => {
    load();
    pa().autocapture();
    const el = target('<div aria-label="Apply coupon">Apply</div>');
    click(el);
    click(el);
    click(el);
    await Promise.resolve();
    vi.advanceTimersByTime(1_500);
    expect(named('rage_click')).toHaveLength(0);
    expect(named('dead_click')).toHaveLength(0);
  });

  it('sends a rage click for 3 clicks within 1 s and 30 px, described without page text', () => {
    load('frustration');
    const el = target('<div aria-label="Apply coupon">Secret page text</div>');
    click(el, 10, 10);
    vi.advanceTimersByTime(200);
    click(el, 20, 25);
    vi.advanceTimersByTime(200);
    click(el, 12, 12);
    click(el, 12, 12); // a fourth in the same burst is the same rage click
    const [r] = named('rage_click');
    expect(named('rage_click')).toHaveLength(1);
    expect(r.d).toEqual({ el: 'div[aria-label="Apply coupon"]' });
    expect(JSON.stringify(r)).not.toContain('Secret');
  });

  it('does not call slow or scattered clicks rage', () => {
    load('frustration');
    const el = target('<div data-testid="hero">x</div>');
    click(el, 10, 10);
    vi.advanceTimersByTime(600);
    click(el, 10, 10);
    vi.advanceTimersByTime(600);
    click(el, 10, 10); // 1.2 s after the first
    click(el, 200, 10); // far away
    click(el, 10, 300);
    expect(named('rage_click')).toHaveLength(0);
  });

  it('sends a dead click when a non-interactive element changes nothing within 1 s', async () => {
    load('frustration');
    const el = target('<p data-testid="hero-image">Private words</p>');
    click(el);
    await Promise.resolve();
    vi.advanceTimersByTime(999);
    expect(named('dead_click')).toHaveLength(0);
    vi.advanceTimersByTime(2);
    const [d] = named('dead_click');
    expect(d.d).toEqual({ el: 'p[data-testid="hero-image"]' });
    expect(JSON.stringify(d)).not.toContain('Private');
  });

  it('is not a dead click when the DOM changes, the page navigates, or the element is interactive', async () => {
    load('frustration');
    const changer = target('<div>open</div>');
    changer.addEventListener('click', () => {
      setTimeout(() => document.body.appendChild(document.createElement('section')), 300);
    });
    click(changer);
    vi.advanceTimersByTime(300);
    await Promise.resolve();
    vi.advanceTimersByTime(800);

    const nav = target('<span>go</span>');
    nav.addEventListener('click', () => history.pushState({}, '', '/elsewhere'));
    click(nav, 200, 200);
    vi.advanceTimersByTime(1_100);

    const button = target('<button>Buy</button>');
    click(button, 400, 400);
    vi.advanceTimersByTime(1_100);

    expect(named('dead_click')).toHaveLength(0);
  });
});

describe('snippet v3: identify (opt-in)', () => {
  it('is off by default: identify does nothing and no event carries a user id', () => {
    load();
    expect(pa().identify('h_9f2c41')).toBe(false);
    pa().event('signup_completed', { plan: 'pro' });
    history.pushState({}, '', '/next');
    expect(JSON.stringify(beacons)).not.toContain('user_id');
    expect(sessionStorage.getItem('_pa_uid')).toBeNull();
  });

  it('attaches the id to later pageviews and events in the tab, never to telemetry', () => {
    load('identify');
    const props = { plan: 'pro' };
    expect(pa().identify('h_9f2c41')).toBe(true);
    pa().event('signup_completed', props);
    expect(props).toEqual({ plan: 'pro' }); // the site's object is not touched
    pa().event('order_completed', { user_id: 'server-said' }); // the site's own value wins
    history.pushState({}, '', '/next');
    window.dispatchEvent(new ErrorEvent('error', { message: 'boom' }));
    hideTab();

    expect(named('signup_completed')[0].d).toEqual({ plan: 'pro', user_id: 'h_9f2c41' });
    expect(named('order_completed')[0].d).toEqual({ user_id: 'server-said' });
    expect(pageviews()[1].d).toEqual({ vw: 1024, user_id: 'h_9f2c41' });
    for (const n of ['engagement', 'js_error']) {
      expect(named(n).length).toBeGreaterThan(0);
      for (const b of named(n)) expect(b.d?.user_id).toBeUndefined();
    }

    // The next page load in the same tab still knows it; identify(null) forgets.
    beacons = [];
    delete (window as unknown as Record<string, unknown>).permagent;
    defineDoc('visibilityState', 'visible');
    load('identify');
    expect(pageviews()[0].d?.user_id).toBe('h_9f2c41');
    expect(pa().identify(null)).toBe(true);
    pa().event('x');
    expect(named('x')[0].d).toBeNull();
  });

  it('refuses values that look like raw PII', () => {
    load('identify');
    expect(pa().identify('jane@example.com')).toBe(false);
    expect(pa().identify('5551234567')).toBe(false);
    expect(pa().identify('+1 (555) 123-4567')).toBe(false);
    expect(sessionStorage.getItem('_pa_uid')).toBeNull();
    pa().event('after_refusal');
    expect(named('after_refusal')[0].d).toBeNull();
    // A short number or an opaque hash is a pseudonymous id, not PII.
    expect(pa().identify('4111 1111 1111 1111')).toBe(false);
    expect(pa().identify('123456')).toBe(true);
    expect(pa().identify('u_8b1e0f')).toBe(true);
    // A dashed UUID that happens to be all digits is an id, not a phone.
    expect(pa().identify('11111111-1111-4111-8111-111111111111')).toBe(true);
  });
});
