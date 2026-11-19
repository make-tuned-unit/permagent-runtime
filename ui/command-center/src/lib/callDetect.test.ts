// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const { invoke, listen } = vi.hoisted(() => ({ invoke: vi.fn(async (..._a: unknown[]): Promise<unknown> => null), listen: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen }));
const { win } = vi.hoisted(() => ({ win: { focused: true, cb: null as null | ((e: { payload: boolean }) => void) } }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({ isFocused: async () => win.focused, onFocusChanged: async (cb: (e: { payload: boolean }) => void) => { win.cb = cb; return () => {}; } }) }));

import {
  calendarNow, callSnapshot, declineNever, declineOnce, listenCallEvents, loadOfferEnabled, loadOfferSeen, neverList, neverRemove,
  watchAppFrontmost, parseCalendarNow, parseCleared, parseNeverList, parseSignal, parseSnapshot, saveOfferEnabled, saveOfferSeen, tabIdOf, webviewIdOf,
} from './callDetect';

const inApp = (on: boolean) => { if (on) (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {}; else delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__; };
beforeEach(() => { invoke.mockReset(); invoke.mockResolvedValue(null); listen.mockReset(); localStorage.clear(); inApp(true); });
afterEach(() => inApp(false));

describe('wire shapes (the contract, exactly)', () => {
  it('maps a signal; off is "none"; tab n is the webview browser-n', () => {
    expect(parseSignal({ tabId: 7, mic: 'active', camera: 'off', sinceMs: 123 })).toEqual({ webviewId: 'browser-7', mic: 'active', cam: 'none', sinceMs: 123 });
    expect(parseSignal({ tabId: 0, mic: 'muted', camera: 'muted', sinceMs: 1 })?.webviewId).toBe('browser-0');
    expect(webviewIdOf(12)).toBe('browser-12');
    expect(tabIdOf('browser-12')).toBe(12);
    expect(tabIdOf('browser-popup-3')).toBeNull();
    expect(tabIdOf('main')).toBeNull();
  });
  it.each([
    null, 'x', {}, { tabId: '7', mic: 'active', camera: 'off', sinceMs: 1 }, { tabId: 1.5, mic: 'active', camera: 'off', sinceMs: 1 },
    { tabId: -1, mic: 'active', camera: 'off', sinceMs: 1 }, { tabId: 1, mic: 'on', camera: 'off', sinceMs: 1 }, { tabId: 1, mic: 'active', camera: 'off' },
    { tabId: 1, mic: 'active', camera: 'off', sinceMs: Infinity },
  ])('drops a signal that is not the documented shape: %j', raw => { expect(parseSignal(raw)).toBeNull(); });
  it('maps the three clear reasons and drops anything else', () => {
    for (const reason of ['ended', 'closed', 'gone'] as const) expect(parseCleared({ tabId: 2, reason })).toEqual({ webviewId: 'browser-2', reason });
    expect(parseCleared({ tabId: 2, reason: 'later' })).toBeNull();
    expect(parseCleared({ reason: 'ended' })).toBeNull();
  });
  it('maps the snapshot, keeping dismissed and dropping bad rows; unsupported is reported', () => {
    const s = parseSnapshot({ captureApi: 'available', tabs: [{ tabId: 1, mic: 'active', camera: 'off', sinceMs: 5, dismissed: true }, { tabId: 2, mic: 'bad' }] })!;
    expect(s.tabs).toEqual([{ webviewId: 'browser-1', mic: 'active', cam: 'none', sinceMs: 5, dismissed: true }]);
    expect(parseSnapshot({ captureApi: 'unsupported', tabs: [] })?.captureApi).toBe('unsupported');
    expect(parseSnapshot({ tabs: 'no' })).toBeNull();
  });
  it('the never list: hosts are shown as they are, apps by name when known', () => {
    expect(parseNeverList([{ kind: 'host', id: 'meet.google.com', addedMs: 1 }, { kind: 'app', id: 'us.zoom.xos', addedMs: 2 }, { kind: 'app', id: 'com.x.y', addedMs: 3 }, { kind: 'odd', id: 'z' }, { kind: 'host' }]))
      .toEqual([{ kind: 'host', id: 'meet.google.com', label: 'meet.google.com' }, { kind: 'app', id: 'us.zoom.xos', label: 'Zoom' }, { kind: 'app', id: 'com.x.y', label: 'com.x.y' }]);
    expect(parseNeverList({})).toBeNull();
  });
  it('calendar_now becomes an event; only the link\'s host survives, never notes', () => {
    const e = parseCalendarNow({ eventId: 'e1', title: ' Acme renewal sync ', startsAtMs: 10, endsAtMs: 20, attendees: [{ name: 'Dana', email: 'd@acme.example' }, { name: '  ' }, { name: 'Priya' }], callLink: 'https://meet.google.com/abc', callHost: 'Meet.Google.com' });
    expect(e).toEqual({ id: 'e1', title: 'Acme renewal sync', startMs: 10, endMs: 20, hasCallLink: true, callHost: 'meet.google.com', people: [{ name: 'Dana', email: 'd@acme.example' }, { name: 'Priya', email: null }] });
    expect(parseCalendarNow({ eventId: 'e2', title: '', startsAtMs: 1, endsAtMs: 2, attendees: [] })).toMatchObject({ title: 'Meeting', hasCallLink: false, callHost: null, people: [] });
    expect(parseCalendarNow(null)).toBeNull();
    expect(parseCalendarNow({ eventId: 'x' })).toBeNull();
  });
});

describe('outside the desktop app everything fails closed and nothing is invoked', () => {
  it('commands answer "nothing"; events are never registered', async () => {
    inApp(false);
    expect(await callSnapshot()).toBeNull();
    expect(await neverList()).toBeNull();
    expect(await neverRemove({ kind: 'host', id: 'x.com' })).toBeNull();
    expect(await declineNever({ host: 'x.com' })).toBeNull();
    expect(await calendarNow()).toBeNull();
    await declineOnce('browser-1');
    const off = await listenCallEvents({ signal: vi.fn(), cleared: vi.fn() });
    off();
    expect(invoke).not.toHaveBeenCalled();
    expect(listen).not.toHaveBeenCalled();
  });
});

describe('commands (UI to shell)', () => {
  it('decline once passes the tab id; never passes the host or the bundle id, and the answer is the stored list', async () => {
    invoke.mockResolvedValueOnce([]);
    await declineOnce('browser-4');
    expect(invoke).toHaveBeenLastCalledWith('call_detect_decline', { scope: 'once', tabId: 4 });
    await declineOnce('browser-popup-1');
    expect(invoke).toHaveBeenCalledTimes(1);
    invoke.mockResolvedValueOnce([{ kind: 'host', id: 'meet.google.com', addedMs: 1 }]);
    expect(await declineNever({ host: 'meet.google.com' })).toEqual([{ kind: 'host', id: 'meet.google.com', label: 'meet.google.com' }]);
    expect(invoke).toHaveBeenLastCalledWith('call_detect_decline', { scope: 'never', host: 'meet.google.com' });
    invoke.mockResolvedValueOnce([]);
    await declineNever({ bundleId: 'us.zoom.xos' });
    expect(invoke).toHaveBeenLastCalledWith('call_detect_decline', { scope: 'never', bundleId: 'us.zoom.xos' });
    await neverRemove({ kind: 'app', id: 'us.zoom.xos' });
    expect(invoke).toHaveBeenLastCalledWith('call_detect_never_remove', { kind: 'app', id: 'us.zoom.xos' });
    await neverList();
    expect(invoke).toHaveBeenLastCalledWith('call_detect_never_list', undefined);
  });
  it('a rejected command is a quiet null, never a throw (a build without it, a full list)', async () => {
    invoke.mockRejectedValue('list full');
    expect(await declineNever({ host: 'x.com' })).toBeNull();
    expect(await calendarNow()).toBeNull();
    expect(await callSnapshot()).toBeNull();
    await expect(declineOnce('browser-1')).resolves.toBeUndefined();
  });
  it('a snapshot from a Mac whose web view cannot say is no snapshot', async () => {
    invoke.mockResolvedValueOnce({ captureApi: 'unsupported', tabs: [] });
    expect(await callSnapshot()).toBeNull();
    invoke.mockResolvedValueOnce({ captureApi: 'available', tabs: [{ tabId: 3, mic: 'active', camera: 'off', sinceMs: 9, dismissed: false }] });
    expect((await callSnapshot())?.tabs[0].webviewId).toBe('browser-3');
  });
  it('the calendar is read through calendar_now, which never prompts', async () => {
    invoke.mockResolvedValueOnce({ eventId: 'e', title: 'T', startsAtMs: 1, endsAtMs: 2, attendees: [] });
    expect((await calendarNow())?.id).toBe('e');
    expect(invoke).toHaveBeenLastCalledWith('calendar_now', undefined);
  });
});

describe('events (shell to UI)', () => {
  it('routes both events and drops malformed payloads', async () => {
    const handlers: Record<string, (e: { payload: unknown }) => void> = {};
    listen.mockImplementation(async (name: string, h: (e: { payload: unknown }) => void) => { handlers[name] = h; return () => {}; });
    const signal = vi.fn(); const cleared = vi.fn();
    await listenCallEvents({ signal, cleared });
    handlers.call_signal({ payload: { tabId: 1, mic: 'active', camera: 'off', sinceMs: 5 } });
    handlers.call_signal({ payload: { tabId: 1, mic: 'loud', camera: 'off', sinceMs: 5 } });
    handlers.call_signal_cleared({ payload: { tabId: 1, reason: 'closed' } });
    handlers.call_signal_cleared({ payload: { tabId: 1, reason: '??' } });
    expect(signal).toHaveBeenCalledTimes(1);
    expect(cleared).toHaveBeenCalledWith({ webviewId: 'browser-1', reason: 'closed' });
  });
  it('if one registration fails the other is undone and it rejects', async () => {
    const off = vi.fn();
    listen.mockResolvedValueOnce(off).mockRejectedValueOnce(new Error('denied'));
    await expect(listenCallEvents({ signal: vi.fn(), cleared: vi.fn() })).rejects.toThrow('denied');
    expect(off).toHaveBeenCalled();
  });
});

describe('what stays in this window', () => {
  it('the master switch defaults to on and remembers off; the first-offer flag is set once', () => {
    expect(loadOfferEnabled()).toBe(true);
    saveOfferEnabled(false); expect(loadOfferEnabled()).toBe(false);
    saveOfferEnabled(true); expect(loadOfferEnabled()).toBe(true);
    expect(loadOfferSeen()).toBe(false);
    saveOfferSeen(); expect(loadOfferSeen()).toBe(true);
  });
});

describe('"in front" is the WINDOW\'s focus (review focus rule)', () => {
  it('clicking into the call page (a child web view) moves the document\'s focus away but not the window\'s: still in front', async () => {
    vi.spyOn(document, 'hasFocus').mockReturnValue(false);
    win.focused = true;
    const seen: boolean[] = [];
    const stop = watchAppFrontmost(f => seen.push(f));
    await new Promise(r => setTimeout(r, 0));
    expect(seen).toEqual([true]);
    win.cb!({ payload: false }); win.cb!({ payload: true });
    expect(seen).toEqual([true, false, true]);
    stop();
    vi.restoreAllMocks();
  });
  it('outside the app it falls back to the document', () => {
    inApp(false);
    vi.spyOn(document, 'hasFocus').mockReturnValue(true);
    const seen: boolean[] = [];
    const stop = watchAppFrontmost(f => seen.push(f));
    expect(seen).toEqual([true]);
    stop();
    vi.restoreAllMocks();
  });
});
