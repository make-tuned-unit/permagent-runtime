/**
 * @vitest-environment jsdom
 *
 * The two live-panel hints call detection adds (design §4d), the tab glyph, the Settings rows and the Browser's
 * wiring to the detector.
 */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
vi.mock('../../lib/callDetect', async orig => ({
  ...(await orig<typeof import('../../lib/callDetect')>()),
  neverList: vi.fn(async () => null), neverRemove: vi.fn(async () => null), declineNever: vi.fn(async () => null), declineOnce: vi.fn(async () => {}),
}));
import { LiveHint, hintText } from './LiveHint';
import { BrowserTabs } from '../browser/BrowserTabs';
import { CallOfferSettings } from '../settings/CallOfferSettings';
import { resetCallOfferStore, useCallOfferStore } from '../../lib/callOfferStore';
import { MEETING_BANNED } from './bannedWords';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let root: Root; let host: HTMLDivElement;
beforeEach(() => { localStorage.clear(); resetCallOfferStore(); host = document.createElement('div'); document.body.append(host); root = createRoot(host); });
afterEach(() => { act(() => root.unmount()); host.remove(); resetCallOfferStore(); });

describe('LiveHint: tab-closed and call-over', () => {
  it('exact lines, singular at one second, no banned word', () => {
    expect(hintText({ code: 'tab-closed', detail: '8' })).toBe('The call tab was closed. Ending the meeting in 8 seconds.');
    expect(hintText({ code: 'tab-closed', detail: '1' })).toBe('The call tab was closed. Ending the meeting in 1 second.');
    expect(hintText({ code: 'call-over' })).toBe('The call looks over. End the meeting when you are ready.');
    expect(hintText({ code: 'tab-closed', detail: '5' })).not.toMatch(MEETING_BANNED);
    expect(hintText({ code: 'call-over' })).not.toMatch(MEETING_BANNED);
  });
  it('neither carries the alert glyph (they are not problems); the countdown uses tabular figures and has one bare button', () => {
    const keep = vi.fn();
    act(() => root.render(<LiveHint hint={{ code: 'tab-closed', detail: '8', action: { label: 'Keep recording', onClick: keep } }} />));
    const line = host.querySelector<HTMLElement>('[role="status"]')!;
    expect(line.querySelector('svg')).toBeNull();
    expect(line.style.fontVariantNumeric).toBe('tabular-nums');
    expect(line.querySelectorAll('button')).toHaveLength(1);
    act(() => line.querySelector('button')!.click());
    expect(keep).toHaveBeenCalledTimes(1);
    act(() => root.render(<LiveHint hint={{ code: 'call-over' }} />));
    expect(host.querySelector('svg')).toBeNull();
    expect(host.querySelectorAll('button')).toHaveLength(0);
  });
});

describe('the tab glyph', () => {
  const tabs = [
    { id: 'a', label: 'Standup - Google Meet', webviewId: 'browser-1', url: 'https://meet.google.com/x', loading: false },
    { id: 'b', label: 'Docs', webviewId: 'browser-2', url: 'https://example.com', loading: false },
  ];
  const mount = (callGlyphs?: Record<string, 'call' | 'notes'>) => act(() => root.render(
    <BrowserTabs tabs={tabs} activeTabId="b" closingTabId={null} onSelectTab={() => {}} onCloseTab={() => {}} onNewTab={() => {}} onCycleTab={() => {}} callGlyphs={callGlyphs} />));
  it('is only on the calling tab, says what it means, is not red and adds no control', () => {
    mount();
    expect(host.querySelector('[data-call-glyph]')).toBeNull();
    const base = host.querySelectorAll('button').length;
    mount({ 'browser-1': 'call' });
    const g = host.querySelectorAll('[data-call-glyph]');
    expect(g).toHaveLength(1);
    expect(g[0].getAttribute('aria-label')).toBe('A call is using the microphone');
    expect(g[0].closest('.pa-btn')!.textContent).toContain('Standup - Google Meet');
    expect(g[0].outerHTML).not.toMatch(/danger/i);
    expect(host.querySelectorAll('button')).toHaveLength(base);
    mount({ 'browser-1': 'notes' });
    expect(host.querySelector('[data-call-glyph]')!.getAttribute('aria-label')).toBe('Notes are being taken on this call');
  });
});

describe('Settings: Meetings', () => {
  it('has the master switch (on by default) and an empty list that says what it is for', () => {
    act(() => root.render(<CallOfferSettings />));
    expect(host.textContent).toContain('Offer to take notes when a call starts');
    expect(host.textContent).toContain('Calls Permagent stays quiet about');
    expect(host.textContent).toContain('Nothing yet.');
    const sw = host.querySelector<HTMLButtonElement>('[role="switch"]')!;
    expect(sw.getAttribute('aria-checked')).toBe('true');
    act(() => sw.click());
    expect(useCallOfferStore.getState().state.config.enabled).toBe(false);
  });
  it('lists each "never" with a Remove that undoes it', () => {
    act(() => useCallOfferStore.getState().setNever([{ kind: 'host', id: 'meet.google.com', label: 'meet.google.com' }, { kind: 'app', id: 'us.zoom.xos', label: 'Zoom' }]));
    act(() => root.render(<CallOfferSettings />));
    expect(host.textContent).toContain('meet.google.com');
    expect(host.textContent).toContain('Zoom');
    const remove = host.querySelector<HTMLButtonElement>('button[aria-label="Remove Zoom"]')!;
    act(() => remove.click());
    expect(useCallOfferStore.getState().state.config.never.map(n => n.id)).toEqual(['meet.google.com']);
    expect(host.textContent).not.toMatch(MEETING_BANNED);
  });
});

describe('the Browser\'s wiring to the detector (source pins)', () => {
  const src = readFileSync(resolve(process.cwd(), 'src/components/browser/Browser.tsx'), 'utf8');
  it('only the confirmed close of a tab tells the detector the owner closed it', () => {
    expect(src.match(/noteOwnerClosed\(/g)).toHaveLength(1);
    const close = src.slice(src.indexOf('const handleCloseTab'));
    expect(close.indexOf("invoke('close_browser'")).toBeGreaterThan(-1);
    expect(close.indexOf('noteOwnerClosed(')).toBeGreaterThan(close.indexOf("invoke('close_browser'"));
    expect(close.indexOf('noteOwnerClosed(')).toBeLessThan(close.indexOf('setTabs('));
    // Only that owner path tells the shell it is an owner close; the programmatic closes omit `owner`.
    expect(src.match(/owner: true/g)).toHaveLength(1);
    expect(close.indexOf('owner: true')).toBeGreaterThan(close.indexOf("invoke('close_browser'"));
    expect(close.indexOf('owner: true')).toBeLessThan(close.indexOf('noteOwnerClosed('));
  });
  it('a pop-out window feeds no detector, and the bookmarks row sits in the offer\'s slot', () => {
    expect(src).toMatch(/if \(detached\) return;\s*useCallOfferStore\.getState\(\)\.publishBrowser/);
    // Visibility comes from the pane's own rectangle (a hidden workspace is zero-size), per Browser instance.
    expect(src).toMatch(/setBrowserVisible\(callViewId, r\.width > 0 && r\.height > 0\)/);
    expect(src).toMatch(/new ResizeObserver\(report\)/); // its own observer: the frozen syncBounds body is not touched
    expect(src).toMatch(/clearBrowser\(callViewId\)/);
    expect(src).toMatch(/<BookmarksSlot>\s*<BookmarksBar/);
  });
});
