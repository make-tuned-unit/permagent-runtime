/**
 * @vitest-environment jsdom
 *
 * The offer's surfaces (design §4, §6): control counts (2 on the strip, 2 in the rail block, 1 for the dot, 1 on
 * a note), the one filled accent, the words, the vocabulary scan, where each one shows, and that the bookmarks
 * row stays mounted (inert) as the height-setter. The Decider is driven through the real store.
 */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
vi.mock('../../lib/callDetect', async orig => ({
  ...(await orig<typeof import('../../lib/callDetect')>()),
  declineOnce: vi.fn(async () => {}), declineNever: vi.fn(async () => null), neverRemove: vi.fn(async () => null),
}));
import { BookmarksSlot, CallOfferBlockBody, RailOfferBlock, STRIP_ROW_PAD, offerAnnouncement } from './CallOfferSurfaces';
import { resetCallOfferStore, useCallOfferStore } from '../../lib/callOfferStore';
import { CHROME_GEOM } from '../browser/browserChrome';
import { control } from '../../styles/tokens';
import { T } from '../../lib/callDecider';
import { CALL_REQUIRED, MEETING_BANNED } from './bannedWords';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
const MEET = 'https://meet.google.com/abc-defg-hij';
const st = () => useCallOfferStore.getState();
let root: Root; let host: HTMLDivElement;
beforeEach(() => { vi.useFakeTimers(); vi.setSystemTime(new Date('2026-11-19T10:00:00Z')); localStorage.clear(); resetCallOfferStore(); host = document.createElement('div'); document.body.append(host); root = createRoot(host); });
afterEach(() => { act(() => root.unmount()); host.remove(); resetCallOfferStore(); vi.useRealTimers(); });

const advance = (ms: number) => act(() => { vi.advanceTimersByTime(ms); });
/** Meet in tab 1 on the microphone for 2 s; the Browser is on screen with `active` in front. */
function call(active: string | null = 'browser-1') {
  act(() => {
    st().publishBrowser('b1', [{ webviewId: 'browser-1', url: MEET, title: 'Standup - Google Meet' }, { webviewId: 'browser-2', url: 'https://example.com/', title: 'Docs' }], active);
    st().dispatch({ type: 'signal', webviewId: 'browser-1', mic: 'active', cam: 'none', sinceMs: Date.now() });
  });
  advance(T.qualifyMs + 50);
}
const strip = () => host.querySelector<HTMLElement>('[data-surface-kind="tab-strip"]');
const block = () => host.querySelector<HTMLElement>('[data-surface-kind="rail-block"]');
const controls = (el: Element) => el.querySelectorAll('button, input, select, textarea, a[href], [role="button"]');
const filled = (el: Element) => el.querySelectorAll('.pa-btn--primary');
const mountStrip = () => act(() => root.render(<BookmarksSlot><div data-testid="bookmarks" style={{ height: 30 }}><button>star</button></div></BookmarksSlot>));
const mountRail = (open = true) => act(() => root.render(<RailOfferBlock open={open} />));

describe('A. the strip', () => {
  it('is not there until a call is offered', () => {
    mountStrip();
    expect(strip()).toBeNull();
    expect(host.querySelector('[data-testid="bookmarks"]')!.parentElement!.hasAttribute('inert')).toBe(false);
  });
  it('shows two controls, one of them the only filled accent, and says "Not recording yet"', () => {
    mountStrip(); call();
    const s = strip()!;
    expect(controls(s)).toHaveLength(2);
    expect(filled(s)).toHaveLength(1);
    expect(filled(s)[0].textContent).toBe('Take notes');
    expect(s.querySelector('button[aria-label="Not this one"]')).not.toBeNull();
    expect(s.textContent).toContain('Google Meet call');
    expect(s.textContent).toContain('Looks at this Mac only. Not recording yet.'); // the first offer ever
    // The live region is the words alone: the buttons are not announced each time it changes.
    const live = s.querySelector('[role="status"]')!;
    expect(live.getAttribute('aria-live')).toBe('polite');
    expect(live.textContent).toBe('Google Meet callLooks at this Mac only. Not recording yet.');
    expect(live.querySelector('button')).toBeNull();
    expect(s.getAttribute('role')).toBeNull();
  });
  it('lies over the bookmarks row, which stays mounted, inert and invisible, so the row\'s height cannot change', () => {
    mountStrip(); call();
    const marks = host.querySelector<HTMLElement>('[data-testid="bookmarks"]')!;
    expect(marks.isConnected).toBe(true);
    expect(marks.parentElement!.hasAttribute('inert')).toBe(true);
    expect(marks.parentElement!.getAttribute('aria-hidden')).toBe('true');
    expect(marks.parentElement!.style.opacity).toBe('0');
    expect(strip()!.style.position).toBe('absolute');
    expect(strip()!.style.inset).toMatch(/0/);
  });
  it('the offer\'s own content is no taller than the bookmarks row (design 4a: the small size keeps the height)', () => {
    const offerContent = STRIP_ROW_PAD.y * 2 + control.small.height + 1;
    const bookmarksRow = CHROME_GEOM.bookmarksPadY * 2 + (13 + CHROME_GEOM.chipPadY * 4) + 1; // the star button and the row's rule
    expect(offerContent).toBeLessThanOrEqual(bookmarksRow);
    expect(STRIP_ROW_PAD.x).toBe(CHROME_GEOM.bookmarksPadX);
  });
  it('after the first offer has gone the caption is plain', () => {
    mountStrip(); call();
    act(() => st().dismiss(st().decision.offer!));
    advance(T.receiptMs + 100);
    act(() => { st().dispatch({ type: 'cleared', webviewId: 'browser-1', reason: 'ended' }); st().dispatch({ type: 'signal', webviewId: 'browser-1', mic: 'active', cam: 'none', sinceMs: Date.now() }); });
    advance(T.qualifyMs + 50);
    expect(strip()!.textContent).toContain('Not recording yet');
    expect(strip()!.textContent).not.toContain('this Mac only');
  });
  it('another tab in front: nothing on the strip (the rail carries it)', () => {
    mountStrip(); call('browser-2');
    expect(strip()).toBeNull();
    expect(st().decision.surface).toBe('rail-block');
  });
  it('Take notes asks the recorder to open Start (pre-filled) and starts nothing; the offer stays up', () => {
    mountStrip(); call();
    act(() => strip()!.querySelector<HTMLButtonElement>('.pa-btn--primary')!.click());
    expect(st().request?.prefill).toMatchObject({ heading: 'New meeting', sub: 'Google Meet call', title: 'Standup', detected: true });
    expect(st().request?.anchor).toBeInstanceOf(HTMLElement);
    expect(strip()).not.toBeNull();
  });
  it('Not this one shows the note with one bare button; Never for the host is honoured and says so; then nothing', () => {
    mountStrip(); call();
    act(() => strip()!.querySelector<HTMLButtonElement>('button[aria-label="Not this one"]')!.click());
    const note = strip()!;
    expect(note.textContent).toContain('Okay, not this call.');
    expect(controls(note)).toHaveLength(1);
    expect(filled(note)).toHaveLength(0);
    expect(note.querySelector('button')!.textContent).toBe('Never for meet.google.com');
    act(() => note.querySelector('button')!.click());
    expect(strip()!.textContent).toContain('Okay. Permagent will not offer for meet.google.com.');
    expect(controls(strip()!)).toHaveLength(0);
    advance(T.neverNoteMs + 50);
    advance(300);
    expect(strip()).toBeNull();
    expect(st().decision.glyphs).toEqual({});
  });
  it('the note leaves by itself after 6 seconds and the bookmarks row is back', () => {
    mountStrip(); call();
    act(() => strip()!.querySelector<HTMLButtonElement>('button[aria-label="Not this one"]')!.click());
    advance(T.receiptMs + 100);
    advance(400); // the exit fade
    expect(strip()).toBeNull();
    expect(host.querySelector('[data-testid="bookmarks"]')!.parentElement!.hasAttribute('inert')).toBe(false);
  });
  it('no banned word, no red, in the offer or its notes; every required phrase is there', () => {
    mountStrip(); call();
    const text = () => strip()!.textContent! + ' ' + Array.from(strip()!.querySelectorAll('[aria-label]')).map(e => e.getAttribute('aria-label')).join(' ');
    expect(text()).not.toMatch(MEETING_BANNED);
    for (const w of CALL_REQUIRED) expect(text()).toContain(w);
    expect(strip()!.innerHTML).not.toMatch(/danger|#f00|red/i);
    act(() => strip()!.querySelector<HTMLButtonElement>('button[aria-label="Not this one"]')!.click());
    expect(text()).not.toMatch(MEETING_BANNED);
  });
  it('announces its line once, in the words it shows', () => {
    mountStrip(); call();
    expect(offerAnnouncement(st().decision.offer!, false)).toBe('Google Meet call. Not recording yet');
  });
  it('never takes focus', () => {
    mountStrip();
    const input = document.createElement('input'); document.body.append(input); input.focus();
    call();
    expect(document.activeElement).toBe(input);
    input.remove();
  });
});

describe('Start open: one filled accent', () => {
  it('Take notes steps back to ghost while its Start popover is open (strip and block)', () => {
    mountStrip(); call();
    expect(filled(strip()!)).toHaveLength(1);
    act(() => st().patchEnv({ startOpen: true }));
    expect(filled(strip()!)).toHaveLength(0);
    expect(strip()!.querySelector('button.pa-btn--ghost')!.textContent).toBe('Take notes');
    act(() => st().patchEnv({ startOpen: false }));
    expect(filled(strip()!)).toHaveLength(1);
  });
  it('the same in the rail block', () => {
    call('browser-2'); mountRail();
    act(() => st().patchEnv({ startOpen: true }));
    expect(filled(block()!)).toHaveLength(0);
    expect(controls(block()!)).toHaveLength(2);
  });
});

describe('the rail note (design 4e): caption size, textMuted, centred in the offer\'s height', () => {
  it('is not the offer\'s bold line, and keeps a min height', () => {
    call('browser-2'); mountRail();
    act(() => block()!.querySelector<HTMLButtonElement>('button[aria-label="Not this one"]')!.click());
    const line = Array.from(block()!.querySelectorAll<HTMLElement>('[role="status"]'))[0];
    expect(line.textContent).toBe('Okay, not this call.');
    expect(line.style.fontWeight).toBe('');
    expect(line.style.color).toMatch(/./);
    expect(line.parentElement!.style.justifyContent).toBe('center');
  });
});

describe('B. the rail block', () => {
  it('shows two controls, one filled, above Record; the strip is not drawn too (one place)', () => {
    call('browser-2'); mountRail();
    const b = block()!;
    expect(controls(b)).toHaveLength(2);
    expect(filled(b)).toHaveLength(1);
    expect(b.textContent).toContain('Google Meet call');
    expect(b.querySelector('button[aria-label="Not this one"]')).not.toBeNull();
    expect(b.textContent).not.toMatch(MEETING_BANNED);
  });
  it('the call is in the tab in front: the strip carries it and the rail stays empty', () => {
    call('browser-1'); mountRail();
    expect(block()).toBeNull();
  });
  it('a collapsed rail has no block: the dot takes over', () => {
    call('browser-2'); act(() => st().patchEnv({ railOpen: false })); mountRail(false);
    expect(block()).toBeNull();
    expect(st().decision.surface).toBe('rail-dot');
  });
  it('too little room: the dot', () => {
    call('browser-2'); act(() => st().patchEnv({ railFits: false })); mountRail();
    expect(block()).toBeNull();
    expect(st().decision.surface).toBe('rail-dot');
  });
  it('Take notes has no anchor (Start opens beside the Record row); Not this one leaves the note with one control and "Never for"', () => {
    call('browser-2'); mountRail();
    act(() => block()!.querySelector<HTMLButtonElement>('.pa-btn--primary')!.click());
    expect(st().request?.anchor).toBeNull();
    act(() => block()!.querySelector<HTMLButtonElement>('button[aria-label="Not this one"]')!.click());
    expect(block()!.textContent).toContain('Okay, not this call.');
    expect(controls(block()!)).toHaveLength(1);
    expect(block()!.querySelector('button')!.textContent).toBe('Never for meet.google.com');
  });
  it('the body is a pure view: the note for an app reads "Never for Zoom"', () => {
    act(() => root.render(<CallOfferBlockBody offer={{ keys: ['k'], kind: 'app', bundleId: 'us.zoom.xos', host: null, name: 'Zoom', line1: 'Zoom call', event: null, never: { kind: 'app', id: 'us.zoom.xos', label: 'Zoom' }, tabTitle: '', binding: { kind: 'app', bundleId: 'us.zoom.xos', name: 'Zoom' } }} first={false} note={{ phase: 'declined', surface: 'rail-block', offer: { keys: ['k'], kind: 'app', bundleId: 'us.zoom.xos', host: null, name: 'Zoom', line1: 'Zoom call', event: null, never: { kind: 'app', id: 'us.zoom.xos', label: 'Zoom' }, tabTitle: '', binding: { kind: 'app', bundleId: 'us.zoom.xos', name: 'Zoom' } } }} />));
    expect(host.textContent).toContain('Never for Zoom');
  });
});
