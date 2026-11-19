// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const { declineOnce, declineNever, neverRemove } = vi.hoisted(() => ({
  declineOnce: vi.fn(async (..._a: unknown[]) => {}),
  declineNever: vi.fn(async (..._a: unknown[]): Promise<unknown> => null),
  neverRemove: vi.fn(async (..._a: unknown[]): Promise<unknown> => null),
}));
vi.mock('./callDetect', async orig => ({ ...(await orig<typeof import('./callDetect')>()), declineOnce, declineNever, neverRemove }));

import { OWNER_CLOSE_WINDOW_MS, resetCallOfferStore, useCallOfferStore } from './callOfferStore';
import { T, type CalEvent } from './callDecider';

const MEET = 'https://meet.google.com/abc-defg-hij';
const st = () => useCallOfferStore.getState();
const T0 = new Date('2026-11-19T10:00:00Z').getTime();
const pub = () => st().publishBrowser([{ webviewId: 'browser-1', url: MEET, title: 'Standup - Google Meet' }], 'browser-1');
const signal = (sinceMs = Date.now()) => st().dispatch({ type: 'signal', webviewId: 'browser-1', mic: 'active', cam: 'none', sinceMs });
const advance = (ms: number) => vi.advanceTimersByTime(ms);

beforeEach(() => { vi.useFakeTimers(); vi.setSystemTime(T0); localStorage.clear(); resetCallOfferStore(); declineOnce.mockClear(); declineNever.mockReset(); declineNever.mockResolvedValue(null); neverRemove.mockReset(); neverRemove.mockResolvedValue(null); });
afterEach(() => { resetCallOfferStore(); vi.useRealTimers(); });

describe('the clock (one timer, the Decider\'s own wake-ups)', () => {
  it('the offer appears by itself 2 s after the microphone came on, with no further event', () => {
    pub(); signal();
    expect(st().decision.offer).toBeNull();
    advance(T.qualifyMs - 50);
    expect(st().decision.offer).toBeNull();
    advance(100);
    expect(st().decision.offer?.line1).toBe('Google Meet call');
    expect(st().decision.surface).toBe('tab-strip');
  });
  it('the note after "Not this one" goes by itself after 6 s and the offer does not return', () => {
    pub(); signal(); advance(T.qualifyMs + 50);
    st().dismiss(st().decision.offer!);
    expect(st().decision.receipt?.phase).toBe('declined');
    advance(T.receiptMs - 100);
    expect(st().decision.receipt).not.toBeNull();
    advance(200);
    expect(st().decision.receipt).toBeNull();
    expect(st().decision.offer).toBeNull();
  });
  it('a dismissed tab is also told to the shell (so a reloaded window knows), apps are not', () => {
    pub(); signal(); advance(T.qualifyMs + 50);
    st().dismiss(st().decision.offer!);
    expect(declineOnce).toHaveBeenCalledWith('browser-1');
  });
  it('the countdown ticks once a second and asks to end at zero, once', () => {
    pub(); signal();
    st().dispatch({ type: 'bind', binding: { kind: 'tab', webviewId: 'browser-1', host: 'meet.google.com' } });
    st().patchEnv({ recorderIdle: false, panelVisible: true });
    st().dispatch({ type: 'cleared', webviewId: 'browser-1', reason: 'closed' });
    st().noteShellClosed('browser-1'); st().noteOwnerClosed('browser-1');
    expect(st().decision.hint).toEqual({ code: 'tab-closed', seconds: 8 });
    advance(1000); expect(st().decision.hint?.seconds).toBe(7);
    advance(6000); expect(st().decision.hint?.seconds).toBe(1);
    expect(st().decision.endMeeting).toBe(false);
    advance(1000);
    expect(st().decision.endMeeting).toBe(true);
    st().endIssued();
    expect(st().decision.endMeeting).toBe(false);
    advance(5000);
    expect(st().decision.endMeeting).toBe(false);
  });
  it('the countdown does not run while its line is off screen, and Keep recording cancels it', () => {
    pub(); signal();
    st().dispatch({ type: 'bind', binding: { kind: 'tab', webviewId: 'browser-1', host: 'meet.google.com' } });
    st().patchEnv({ recorderIdle: false, panelVisible: false });
    st().dispatch({ type: 'cleared', webviewId: 'browser-1', reason: 'closed' });
    st().noteShellClosed('browser-1'); st().noteOwnerClosed('browser-1');
    advance(30_000);
    expect(st().decision).toMatchObject({ hint: null, endMeeting: false });
    st().patchEnv({ panelVisible: true });
    advance(3000);
    st().dispatch({ type: 'keep' });
    advance(30_000);
    expect(st().decision).toMatchObject({ hint: null, endMeeting: false });
  });
});

describe('the close of a tab needs both witnesses', () => {
  const bound = () => {
    pub(); signal();
    st().dispatch({ type: 'bind', binding: { kind: 'tab', webviewId: 'browser-1', host: 'meet.google.com' } });
    st().patchEnv({ recorderIdle: false, panelVisible: true });
    st().dispatch({ type: 'cleared', webviewId: 'browser-1', reason: 'closed' });
  };
  it('the shell alone (a pop-out, an OAuth tab, a reap) is not the owner closing the tab', () => {
    bound(); st().noteShellClosed('browser-1');
    advance(20_000);
    expect(st().decision.hint?.code).not.toBe('tab-closed');
    expect(st().decision.endMeeting).toBe(false);
  });
  it('the Browser alone is not enough either', () => {
    bound(); st().noteOwnerClosed('browser-1');
    advance(OWNER_CLOSE_WINDOW_MS + 1000);
    st().noteShellClosed('browser-1'); // too late to pair with it
    expect(st().decision.hint?.code).not.toBe('tab-closed');
  });
  it('either order counts', () => {
    bound(); st().noteOwnerClosed('browser-1'); advance(1000); st().noteShellClosed('browser-1');
    expect(st().decision.hint?.code).toBe('tab-closed');
  });
});

describe('Never for, the list and the master switch', () => {
  it('Never is applied at once and the shell\'s stored list replaces ours', async () => {
    pub(); signal(); advance(T.qualifyMs + 50);
    st().dismiss(st().decision.offer!);
    declineNever.mockResolvedValue([{ kind: 'host', id: 'meet.google.com', label: 'meet.google.com' }, { kind: 'host', id: 'zoom.us', label: 'zoom.us' }]);
    st().never();
    expect(st().decision.receipt?.phase).toBe('never');
    expect(declineNever).toHaveBeenCalledWith({ host: 'meet.google.com' });
    await vi.advanceTimersByTimeAsync(0);
    expect(st().state.config.never.map(n => n.id)).toEqual(['meet.google.com', 'zoom.us']);
  });
  it('Remove forgets it here at once and in the shell', async () => {
    st().setNever([{ kind: 'host', id: 'meet.google.com', label: 'meet.google.com' }]);
    neverRemove.mockResolvedValue([]);
    st().removeNever({ kind: 'host', id: 'meet.google.com', label: 'meet.google.com' });
    expect(st().state.config.never).toEqual([]);
    expect(neverRemove).toHaveBeenCalledWith({ kind: 'host', id: 'meet.google.com', label: 'meet.google.com' });
  });
  it('the master switch is remembered and removes every surface', () => {
    pub(); signal(); advance(T.qualifyMs + 50);
    expect(st().decision.offer).not.toBeNull();
    st().setEnabled(false);
    expect(st().decision).toMatchObject({ offer: null, glyphs: {} });
    expect(localStorage.getItem('permagent.callOffer.enabled')).toBe('off');
    st().setEnabled(true);
    expect(st().decision.offer).not.toBeNull();
  });
  it('the first-offer wording is used until the first offer has gone', () => {
    pub(); signal(); advance(T.qualifyMs + 50);
    expect(st().decision.firstOffer).toBe(true);
    st().dismiss(st().decision.offer!);
    expect(st().decision.firstOffer).toBe(false);
    expect(localStorage.getItem('permagent.callOffer.seen')).toBe('1');
  });
});

describe('Take notes', () => {
  it('only leaves a request for the recorder; it starts nothing and the offer stays', () => {
    pub(); signal(); advance(T.qualifyMs + 50);
    const el = document.createElement('button');
    st().takeNotes(st().decision.offer!, el);
    const r = st().request!;
    expect(r.fromTab).toBe(true);
    expect(r.anchor).toBe(el);
    expect(r.prefill).toMatchObject({ heading: 'New meeting', sub: 'Google Meet call', title: 'Standup', detected: true });
    expect(st().decision.offer).not.toBeNull();
    st().consumeRequest(r.seq);
    expect(st().request).toBeNull();
  });
  it('the calendar event names it and fills the people', () => {
    const e: CalEvent = { id: 'e', title: 'Acme renewal sync', startMs: T0, endMs: T0 + 3_600_000, callHost: 'meet.google.com', hasCallLink: true, people: [{ name: 'Dana', email: 'd@x.example' }] };
    st().setCalendar(e); pub(); signal(); advance(T.qualifyMs + 50);
    st().takeNotes(st().decision.offer!);
    expect(st().request!.prefill).toMatchObject({ heading: 'Acme renewal sync', sub: 'From your calendar', people: [{ displayName: 'Dana', email: 'd@x.example' }] });
  });
});

describe('the env patch', () => {
  it('a patch that changes nothing does not rebuild the decision', () => {
    pub();
    const before = st().decision;
    st().patchEnv({ railOpen: true, appFrontmost: true });
    expect(st().decision).toBe(before);
    st().patchEnv({ railOpen: false });
    expect(st().decision).not.toBe(before);
  });
  it('clearing the Browser puts Build off screen and the offer moves to the rail', () => {
    pub(); signal(); advance(T.qualifyMs + 50);
    expect(st().decision.surface).toBe('tab-strip');
    st().clearBrowser();
    expect(st().decision.surface).toBe('rail-block');
  });
});
