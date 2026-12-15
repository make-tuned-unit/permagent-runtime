/** @vitest-environment jsdom */
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

type Tokens = typeof import('./tokens');

const EVENT = 'permagent-appearance-changed';

async function loadTokens(tauri: boolean) {
  vi.resetModules();
  const handlers = new Map<string, () => void>();
  const emit = vi.fn().mockResolvedValue(undefined);
  const listen = vi.fn(async (name: string, fn: () => void) => { handlers.set(name, fn); return () => {}; });
  vi.doMock('@tauri-apps/api/event', () => ({ emit, listen }));
  if (tauri) (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
  const tokens: Tokens = await import('./tokens');
  await new Promise(r => setTimeout(r, 0));
  return { tokens, emit, listen, handlers };
}

describe('cross-window appearance sync', () => {
  beforeEach(() => { localStorage.clear(); });
  afterEach(() => {
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
    vi.doUnmock('@tauri-apps/api/event');
    localStorage.clear();
  });

  it('never persists the resolved graphite theme as a preference', async () => {
    const { tokens } = await loadTokens(false);
    tokens.setTheme('graphite');
    expect(tokens.getTheme()).toBe('graphite');
    expect(localStorage.getItem('permagent-theme')).toBeNull();
    tokens.setTheme('aurora');
    expect(localStorage.getItem('permagent-theme')).toBe('aurora');
  });

  it('re-reads storage on focus and on becoming visible', async () => {
    const { tokens } = await loadTokens(false);
    expect(tokens.getTheme()).toBe('dark');
    // Another window wrote the preference without a storage event reaching us.
    localStorage.setItem('permagent-theme', 'aurora');
    localStorage.setItem('permagent-text-scale', '1.25');
    window.dispatchEvent(new Event('focus'));
    expect(tokens.getTheme()).toBe('aurora');
    expect(tokens.getTextScale()).toBe(1.25);

    localStorage.setItem('permagent-theme', 'silver');
    document.dispatchEvent(new Event('visibilitychange'));
    expect(tokens.getTheme()).toBe('silver');
  });

  it('updates CSS motion on storage events or focus without waiting for a component to mount', async () => {
    const { tokens } = await loadTokens(false);
    tokens.setReduceMotion(false);
    const ds = document.documentElement.dataset;
    expect(ds.reduceMotion).toBe('false');
    localStorage.setItem('permagent-reduce-motion', 'true');
    window.dispatchEvent(new StorageEvent('storage', { key: 'permagent-reduce-motion', newValue: 'true' }));
    expect(ds.reduceMotion).toBe('true');
    localStorage.setItem('permagent-reduce-motion', 'false');
    window.dispatchEvent(new Event('focus'));
    expect(ds.reduceMotion).toBe('false');
  });

  it('emits the new values in a Tauri event payload on user changes', async () => {
    const { tokens, emit, listen } = await loadTokens(true);
    expect(listen).toHaveBeenCalledWith(EVENT, expect.any(Function));
    tokens.setTheme('aurora');
    tokens.setTextScale(1.5);
    await new Promise(r => setTimeout(r, 0));
    expect(emit).toHaveBeenCalledTimes(2);
    // Only the key that changed, plus this window's source id.
    expect(emit).toHaveBeenNthCalledWith(1, EVENT, { source: expect.any(String), theme: 'aurora' });
    expect(emit).toHaveBeenNthCalledWith(2, EVENT, { source: expect.any(String), textScale: 1.5 });
    const [first, second] = emit.mock.calls.map(c => c[1] as { source: string });
    expect(first!.source).toBe(second!.source);
  });

  it('applies a received payload without waiting for storage, validates it, and never echoes', async () => {
    const { tokens, emit, handlers } = await loadTokens(true);
    const notified = vi.fn();
    const off = tokens.onThemeChange(notified);
    const receive = handlers.get(EVENT)!;
    // localStorage still holds the OLD value: the payload alone must win.
    (receive as unknown as (e: unknown) => void)({ payload: { source: 'other', theme: 'silver', textScale: 1.25 } });
    expect(tokens.getTheme()).toBe('silver');
    expect(tokens.getTextScale()).toBe(1.25);
    expect(notified).toHaveBeenCalledTimes(1);

    // Unchanged -> no notify; malformed -> ignored.
    (receive as unknown as (e: unknown) => void)({ payload: { source: 'other', theme: 'silver', textScale: 1.25 } });
    (receive as unknown as (e: unknown) => void)({ payload: { source: 'other', theme: 'nonsense', textScale: 'big' } });
    (receive as unknown as (e: unknown) => void)({});
    expect(tokens.getTheme()).toBe('silver');
    expect(notified).toHaveBeenCalledTimes(1);

    await new Promise(r => setTimeout(r, 0));
    expect(emit).not.toHaveBeenCalled();
    off();
  });

  it('ignores its own echo, and an event touches only the key it carries', async () => {
    const { tokens, emit, handlers } = await loadTokens(true);
    const receive = handlers.get(EVENT)! as unknown as (e: unknown) => void;
    tokens.setTheme('aurora');
    await new Promise(r => setTimeout(r, 0));
    const own = emit.mock.calls[0]![1] as { source: string };

    // Another window then changes the theme; our own (older) echo arrives after.
    receive({ payload: { source: 'other', theme: 'silver' } });
    expect(tokens.getTheme()).toBe('silver');
    receive({ payload: { ...own, theme: 'aurora' } });
    expect(tokens.getTheme()).toBe('silver');

    // A text-scale event leaves the theme alone, and a theme event the scale.
    receive({ payload: { source: 'other', textScale: 1.5 } });
    expect(tokens.getTextScale()).toBe(1.5);
    expect(tokens.getTheme()).toBe('silver');
    receive({ payload: { source: 'other', theme: 'dark' } });
    expect(tokens.getTheme()).toBe('dark');
    expect(tokens.getTextScale()).toBe(1.5);
  });

  it('a cross-window theme change lands with transitions disabled (motion rule 7)', async () => {
    const { tokens } = await loadTokens(false);
    let disabledDuringNotify = false;
    const off = tokens.onThemeChange(() => {
      if (document.documentElement.classList.contains('pa-no-transitions')) disabledDuringNotify = true;
    });
    localStorage.setItem('permagent-theme', 'aurora');
    window.dispatchEvent(new Event('focus'));
    expect(tokens.getTheme()).toBe('aurora');
    expect(disabledDuringNotify).toBe(true);
    off();
  });

  it('does not emit outside Tauri', async () => {
    const { tokens, emit, listen } = await loadTokens(false);
    tokens.setTheme('silver');
    await new Promise(r => setTimeout(r, 0));
    expect(listen).not.toHaveBeenCalled();
    expect(emit).not.toHaveBeenCalled();
  });
});

describe('index.html pre-hydration shell colours', () => {
  it('match THEME_GRADIENTS (silver paints the page ground, not the white header)', async () => {
    vi.resetModules();
    const { THEME_GRADIENTS, getThemedColors, setTheme } = await import('./tokens');
    const html = readFileSync(resolve(__dirname, '../../index.html'), 'utf8');
    for (const id of ['dark', 'aurora', 'graphite'] as const) {
      expect(html, `index.html must paint ${id} shell ${THEME_GRADIENTS[id].shell}`).toContain(`'${THEME_GRADIENTS[id].shell}'`);
    }
    // Silver's `shell` gradient is the white header; the document ground the
    // script paints before React is silver's page background.
    setTheme('silver');
    expect(html).toContain(`'${getThemedColors().bg}'`);
    expect(html).toContain("preference === 'slate'");
    setTheme('dark');
  });

  it('paints the right shell and dark class for every stored preference when executed', async () => {
    vi.resetModules();
    const { THEME_GRADIENTS, getThemedColors, setTheme } = await import('./tokens');
    const html = readFileSync(resolve(__dirname, '../../index.html'), 'utf8');
    const code = /<script>([\s\S]*?)<\/script>/.exec(html)![1]!;
    setTheme('silver');
    const silverGround = getThemedColors().bg;
    setTheme('dark');
    const run = (stored: string | null, osDark: boolean) => {
      const classes = new Set<string>();
      const style: Record<string, string> = {};
      const fakeWindow = { matchMedia: (q: string) => ({ matches: q.includes('dark') ? osDark : !osDark }) };
      const fakeDocument = { documentElement: { style, classList: { add: (c: string) => classes.add(c) } } };
      const fakeStorage = { getItem: () => stored };
      new Function('window', 'document', 'localStorage', code)(fakeWindow, fakeDocument, fakeStorage);
      return { bg: style.background, scheme: style.colorScheme, dark: classes.has('dark') };
    };
    const cases: Array<[string | null, boolean, string, boolean]> = [
      [null, false, THEME_GRADIENTS.dark.shell, true],
      ['dark', false, THEME_GRADIENTS.dark.shell, true],
      ['aurora', false, THEME_GRADIENTS.aurora.shell, true],
      ['silver', true, silverGround, false],
      ['slate', true, silverGround, false],
      ['system', true, THEME_GRADIENTS.graphite.shell, true],
      ['system', false, silverGround, false],
    ];
    for (const [stored, osDark, bg, dark] of cases) {
      const got = run(stored, osDark);
      expect(got.bg, `${stored}/${osDark ? 'os-dark' : 'os-light'}`).toBe(bg);
      expect(got.dark, `${stored} dark class`).toBe(dark);
      expect(got.scheme).toBe(dark ? 'dark' : 'light');
    }
  });
});
