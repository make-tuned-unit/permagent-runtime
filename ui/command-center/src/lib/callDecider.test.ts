import { describe, expect, it } from 'vitest';
import {
  CALL_OVER_LINE, DECLINED_LINE, ENV0, T, classifyUrl, cleanTabTitle, countdownLine, decide, glyphTooltip, initialState, matchEvent,
  neverDone, neverLabel, nextWakeAt, offerCaption, panelVisibleFor, pickSurface, prefillForEvent, prefillForOffer, reduce, hostOf,
  type Action, type CalEvent, type DeciderState, type Env,
} from './callDecider';

const MEET = 'https://meet.google.com/abc-defg-hij';
const t0 = 1_000_000;
type CS = 'none' | 'active' | 'muted';
const sig = (now: number, id = 'browser-1', mic: CS = 'active', cam: CS = 'none', sinceMs = now): Action => ({ type: 'signal', now, webviewId: id, mic, cam, sinceMs });
const gone = (now: number, id = 'browser-1', reason: 'ended' | 'closed' | 'gone' = 'ended'): Action => ({ type: 'cleared', now, webviewId: id, reason });
const ev = (over: Partial<CalEvent> = {}): CalEvent => ({
  id: 'e1', title: 'Acme renewal sync', startMs: t0, endMs: t0 + 3_600_000, callHost: 'meet.google.com', hasCallLink: true,
  people: [{ name: 'Dana Whitfield', email: 'dana@acme.example' }], ...over,
});

function run(actions: Action[], from: DeciderState = initialState()): DeciderState { return actions.reduce(reduce, from); }
const env = (e: Partial<Env>, now = t0): Action => ({ type: 'env', now, env: e });
const meta = (now: number, id = 'browser-1', url = MEET, title = 'Standup - Google Meet'): Action => ({ type: 'tabMeta', now, tabs: [{ webviewId: id, url, title }] });
/** Meet open in the active Build tab, microphone on at t0. */
function meetOn(extra: Action[] = []): DeciderState {
  return run([env({ buildVisible: true, activeWebviewId: 'browser-1' }), meta(t0), sig(t0, 'browser-1'), ...extra]);
}

describe('urls and titles', () => {
  it('classifies the known call hosts and names only the ones in the fixed table', () => {
    expect(classifyUrl(MEET)).toEqual({ host: 'meet.google.com', known: true, name: 'Google Meet' });
    expect(classifyUrl('https://acme.zoom.us/j/123')).toMatchObject({ known: true, name: 'Zoom' });
    expect(classifyUrl('https://meet.jit.si/room')).toMatchObject({ known: true, name: null });
    expect(classifyUrl('https://discord.com/channels/1/2')).toMatchObject({ known: true, name: 'Discord' });
    expect(classifyUrl('https://discord.com/')).toMatchObject({ known: false });
    expect(classifyUrl('https://chatgpt.com/')).toEqual({ host: 'chatgpt.com', known: false, name: null });
    expect(classifyUrl('about:blank')).toEqual({ host: null, known: false, name: null });
    expect(hostOf('https://www.Example.com/x')).toBe('example.com');
  });
  it('cleans the tab title of its site suffix; a code, the host or nothing means no title', () => {
    expect(cleanTabTitle('Standup - Google Meet', 'meet.google.com')).toBe('Standup');
    expect(cleanTabTitle('Meet – abc-defg-hij', 'meet.google.com')).toBeNull();
    expect(cleanTabTitle('meet.google.com', 'meet.google.com')).toBeNull();
    expect(cleanTabTitle('', 'meet.google.com')).toBeNull();
    expect(cleanTabTitle('Acme | Zoom', 'acme.zoom.us')).toBe('Acme');
  });
});

describe('qualifying and letting go', () => {
  it('shows no offer until the microphone has been on for 2 s, unbroken', () => {
    const s = meetOn();
    expect(decide(s, t0 + T.qualifyMs - 1).offer).toBeNull();
    expect(decide(s, t0 + T.qualifyMs).offer?.line1).toBe('Google Meet call');
  });
  it('a blink on the microphone never qualifies', () => {
    const s = run([env({}), meta(t0), sig(t0, 'browser-1'), sig(t0 + 500, 'browser-1', 'none', 'none', t0)]);
    expect(decide(s, t0 + 5000).offer).toBeNull();
    expect(decide(s, t0 + 5000).glyphs).toEqual({ 'browser-1': 'call' }); // still inside the grace: the glyph alone
  });
  it('a muted microphone still counts as being in the call', () => {
    const s = run([env({}), meta(t0), sig(t0, 'browser-1', 'muted')]);
    expect(decide(s, t0 + 2000).offer).not.toBeNull();
  });
  it('the offer goes 8 s after capture stops, with no trace', () => {
    let s = meetOn();
    s = reduce(s, sig(t0 + 20_000, 'browser-1', 'none', 'none', t0)); // off: Rust's grace begins
    expect(decide(s, t0 + 27_999).offer).not.toBeNull();
    s = reduce(s, gone(t0 + 28_000)); // `call_signal_cleared: ended`, 8 s later
    const d = decide(s, t0 + 28_000);
    expect(d.offer).toBeNull();
    expect(d.receipt).toBeNull();
    expect(d.glyphs).toEqual({});
  });
  it('a reload (a gap under 8 s) is the same call: a dismissed offer does not return', () => {
    let s = meetOn();
    s = reduce(s, { type: 'dismiss', now: t0 + 3000, offer: decide(s, t0 + 3000).offer! });
    s = reduce(s, sig(t0 + 4000, 'browser-1', 'none', 'none', t0));
    s = reduce(s, sig(t0 + 6000, 'browser-1', 'active', 'none', t0)); // the same session: Rust never said it ended
    expect(decide(s, t0 + 20_000).offer).toBeNull();
  });
  it('after the 8 s the same tab on the microphone is a new call and a new offer', () => {
    let s = meetOn();
    s = reduce(s, { type: 'dismiss', now: t0 + 3000, offer: decide(s, t0 + 3000).offer! });
    s = reduce(s, sig(t0 + 4000, 'browser-1', 'none', 'none', t0));
    s = reduce(s, gone(t0 + 12_000));
    s = reduce(s, sig(t0 + 14_000, 'browser-1')); // a new session: a new sinceMs
    expect(decide(s, t0 + 16_000).offer).not.toBeNull();
  });
  it('a tab that vanished is gone at once, with no offer, no glyph and no note', () => {
    let s = meetOn();
    s = reduce(s, gone(t0 + 5000, 'browser-1', 'gone'));
    expect(decide(s, t0 + 5000)).toMatchObject({ offer: null, receipt: null, glyphs: {} });
    expect(nextWakeAt(s, t0 + 5000)).toBeNull();
  });
  it('a snapshot that says it was already dismissed (a reloaded window) shows nothing and no note', () => {
    let s = run([env({}), meta(t0), sig(t0, 'browser-1')]);
    s = reduce(s, { type: 'markDismissed', now: t0, keys: [`tab:browser-1:${t0}`] });
    expect(decide(s, t0 + 5000)).toMatchObject({ offer: null, receipt: null });
  });
  it('a stuck session that is never cleared is dropped after a backstop', () => {
    let s = meetOn();
    s = reduce(s, sig(t0 + 3000, 'browser-1', 'none', 'none', t0));
    expect(decide(s, t0 + 3000 + T.letGoMs + 2000).glyphs).toEqual({});
  });
});

describe('what is a call', () => {
  const on = (url: string, cam: 'none' | 'active' | 'muted' = 'none', events: CalEvent[] = []) =>
    run([env({}), meta(t0, 'browser-1', url, 'Page'), { type: 'calendar', now: t0, events }, sig(t0, 'browser-1', 'active', cam)]);
  it('a known host is offered by name; an unnamed known host reads "A call in this tab"', () => {
    expect(decide(on('https://meet.jit.si/x'), t0 + 2000).offer?.line1).toBe('A call in this tab');
    expect(decide(on('https://acme.zoom.us/j/1'), t0 + 2000).offer?.line1).toBe('Zoom call');
  });
  it('a page that only listens is the glyph and never an offer', () => {
    const d = decide(on('https://example.com/mic-test'), t0 + 5000);
    expect(d.offer).toBeNull();
    expect(d.glyphs).toEqual({ 'browser-1': 'call' });
  });
  it('another host with the camera on is a probable call', () => {
    expect(decide(on('https://example.com/room', 'active'), t0 + 2000).offer?.line1).toBe('A call in this tab');
  });
  it('another host with the microphone is a call only with a calendar link within 10 minutes', () => {
    expect(decide(on('https://example.com/room', 'none', [ev({ hasCallLink: true, callHost: null })]), t0 + 2000).offer?.line1).toBe('Acme renewal sync');
    expect(decide(on('https://example.com/room', 'none', [ev({ hasCallLink: false, callHost: null })]), t0 + 2000).offer).toBeNull();
    expect(decide(on('https://example.com/room', 'none', [ev({ startMs: t0 + 11 * 60_000, endMs: t0 + 70 * 60_000 })]), t0 + 2000).offer).toBeNull();
  });
  it('an event with a link to a different host does not rename the call', () => {
    const e = ev({ callHost: 'zoom.us' });
    expect(decide(on(MEET, 'none', [e]), t0 + 2000).offer?.line1).toBe('Google Meet call');
  });
  it('the calendar event names the offer and fills Start; caption says so', () => {
    const d = decide(on(MEET, 'none', [ev()]), t0 + 2000);
    expect(d.offer?.line1).toBe('Acme renewal sync');
    expect(offerCaption(d.offer!, false)).toBe('From your calendar. Not recording yet.');
    expect(prefillForOffer(d.offer!)).toMatchObject({ heading: 'Acme renewal sync', sub: 'From your calendar', title: 'Acme renewal sync', detected: true, people: [{ displayName: 'Dana Whitfield', email: 'dana@acme.example' }] });
  });
  it('matchEvent prefers the same host, then any link, then the nearest', () => {
    const a = ev({ id: 'a', callHost: 'zoom.us', startMs: t0 + 1000 });
    const b = ev({ id: 'b', callHost: 'meet.google.com', startMs: t0 + 5 * 60_000 });
    const c = ev({ id: 'c', hasCallLink: false, callHost: null, startMs: t0 });
    expect(matchEvent([a, b, c], 'meet.google.com', t0)?.id).toBe('b');
    expect(matchEvent([c], null, t0)).toBeNull(); // an event with no call link is not a call's event
    expect(matchEvent([], null, t0)).toBeNull();
  });
});

describe('apps other than Permagent', () => {
  const app = (browser: boolean): Action => ({ type: 'apps', now: t0, apps: [{ bundleId: 'us.zoom.xos', name: 'Zoom', browser }] });
  it('a native call app is offered after 2 s, and Permagent in the background puts it in the menu bar', () => {
    const s = run([env({ appFrontmost: false, menuBarBuilt: true }), app(false)]);
    expect(decide(s, t0 + 1999).offer).toBeNull();
    const d = decide(s, t0 + 2000);
    expect(d.offer?.line1).toBe('Zoom call');
    expect(d.surface).toBe('menu-bar');
  });
  it('a browser on the microphone is offered only with a call link within 10 minutes', () => {
    expect(decide(run([app(true)]), t0 + 3000).offer).toBeNull();
    expect(decide(run([{ type: 'calendar', now: t0, events: [ev()] }, app(true)]), t0 + 3000).offer?.line1).toBe('Acme renewal sync');
  });
  it('a call in a Build tab can never also be offered as the browser', () => {
    const s = run([{ type: 'calendar', now: t0, events: [ev()] }, meta(t0), sig(t0, 'browser-1'), { type: 'apps', now: t0, apps: [{ bundleId: 'com.apple.Safari', name: 'Safari', browser: true }] }]);
    expect(decide(s, t0 + 3000).offer?.kind).toBe('tab');
  });
  it('one offer at a time: the tab outranks the app', () => {
    const s = run([meta(t0), sig(t0, 'browser-1'), app(false)]);
    expect(decide(s, t0 + 3000).offer?.kind).toBe('tab');
  });
});

describe('which surface (design 3.1, first match wins)', () => {
  const offerOf = (s: DeciderState) => decide(s, t0 + 3000).offer!;
  it('1. the calling tab is active in a visible Browser: the tab strip', () => {
    const s = meetOn();
    expect(decide(s, t0 + 3000).surface).toBe('tab-strip');
  });
  it('another tab is active: the rail', () => {
    const s = meetOn([env({ activeWebviewId: 'browser-2' })]);
    expect(decide(s, t0 + 3000).surface).toBe('rail-block');
  });
  it('Build is not the current view: the rail', () => {
    const s = meetOn([env({ buildVisible: false })]);
    expect(decide(s, t0 + 3000).surface).toBe('rail-block');
  });
  it('2/3. the rail is expanded: the block; collapsed or too short: the dot', () => {
    const base = meetOn([env({ buildVisible: false })]);
    expect(pickSurface(offerOf(base), { ...ENV0, railOpen: true })).toBe('rail-block');
    expect(pickSurface(offerOf(base), { ...ENV0, railOpen: false })).toBe('rail-dot');
    expect(pickSurface(offerOf(base), { ...ENV0, railFits: false })).toBe('rail-dot');
  });
  it('4. Permagent is not frontmost: the menu bar (rendered by another node)', () => {
    const s = meetOn([env({ appFrontmost: false, menuBarBuilt: true })]);
    expect(decide(s, t0 + 3000).surface).toBe('menu-bar');
  });
  it('the same offer moves with the owner; a dismiss on one surface covers all', () => {
    let s = meetOn();
    const o = decide(s, t0 + 3000).offer!;
    s = reduce(s, { type: 'dismiss', now: t0 + 3000, offer: o });
    s = reduce(s, env({ appFrontmost: false }, t0 + 3500));
    expect(decide(s, t0 + 9100).offer).toBeNull();
    s = reduce(s, env({ appFrontmost: true, activeWebviewId: 'browser-2' }, t0 + 9200));
    expect(decide(s, t0 + 9300).offer).toBeNull();
  });
});

describe('the owner says no', () => {
  it('a dismiss shows the note for 6 s in the same surface, then nothing', () => {
    let s = meetOn();
    s = reduce(s, { type: 'dismiss', now: t0 + 3000, offer: decide(s, t0 + 3000).offer! });
    const d = decide(s, t0 + 3001);
    expect(d.offer).toBeNull();
    expect(d.receipt).toMatchObject({ phase: 'declined', surface: 'tab-strip' });
    expect(decide(s, t0 + 3000 + T.receiptMs - 1).receipt).not.toBeNull();
    expect(decide(s, t0 + 3000 + T.receiptMs).receipt).toBeNull();
    expect(decide(s, t0 + 3000 + T.receiptMs).offer).toBeNull();
  });
  it('the menu bar has no note', () => {
    let s = meetOn([env({ appFrontmost: false, menuBarBuilt: true })]);
    s = reduce(s, { type: 'dismiss', now: t0 + 3000, offer: decide(s, t0 + 3000).offer! });
    expect(decide(s, t0 + 3001).receipt).toBeNull();
  });
  it('dismissing the call also covers the calendar event it is known by', () => {
    let s = run([{ type: 'calendar', now: t0, events: [ev()] }, meta(t0), sig(t0, 'browser-1')]);
    s = reduce(s, { type: 'dismiss', now: t0 + 3000, offer: decide(s, t0 + 3000).offer! });
    s = reduce(s, gone(t0 + 12_000));
    s = reduce(s, sig(t0 + 14_000, 'browser-1'));
    expect(decide(s, t0 + 17_000).offer).toBeNull(); // a new session, the same meeting
  });
  it('Never for the host is honoured at once, in a new tab, and removes the glyph', () => {
    let s = meetOn();
    s = reduce(s, { type: 'dismiss', now: t0 + 3000, offer: decide(s, t0 + 3000).offer! });
    s = reduce(s, { type: 'never', now: t0 + 3500 });
    const note = decide(s, t0 + 3501).receipt!;
    expect(note.phase).toBe('never');
    expect(neverDone(note.offer.never)).toBe('Okay. Permagent will not offer for meet.google.com.');
    expect(neverLabel(note.offer.never)).toBe('Never for meet.google.com');
    expect(decide(s, t0 + 3500 + T.neverNoteMs).receipt).toBeNull();
    expect(s.config.never).toEqual([{ kind: 'host', id: 'meet.google.com', label: 'meet.google.com' }]);
    const again = run([meta(t0 + 60_000, 'browser-9', 'https://meet.google.com/zzz-yyyy-xxx'), sig(t0 + 60_000, 'browser-9')], s);
    const d = decide(again, t0 + 70_000);
    expect(d.offer).toBeNull();
    expect(d.glyphs).toEqual({});
  });
  it('Never for an app', () => {
    let s = run([{ type: 'apps', now: t0, apps: [{ bundleId: 'us.zoom.xos', name: 'Zoom', browser: false }] }]);
    s = reduce(s, { type: 'dismiss', now: t0 + 3000, offer: decide(s, t0 + 3000).offer! });
    s = reduce(s, { type: 'never', now: t0 + 3100 });
    expect(neverLabel(s.config.never[0])).toBe('Never for Zoom');
    s = reduce(s, { type: 'apps', now: t0 + 20_000, apps: [] });
    s = reduce(s, { type: 'apps', now: t0 + 40_000, apps: [{ bundleId: 'us.zoom.xos', name: 'Zoom', browser: false }] });
    expect(decide(s, t0 + 45_000).offer).toBeNull();
  });
  it('removing it from the list brings offers back', () => {
    let s = initialState({ never: [{ kind: 'host', id: 'meet.google.com', label: 'meet.google.com' }] });
    s = run([meta(t0), sig(t0, 'browser-1')], s);
    expect(decide(s, t0 + 3000).offer).toBeNull();
    s = reduce(s, { type: 'config', now: t0 + 3000, config: { never: [] } });
    expect(decide(s, t0 + 3000).offer).not.toBeNull();
  });
  it('a subdomain is covered by its parent', () => {
    const s = run([meta(t0, 'browser-1', 'https://acme.zoom.us/j/1'), sig(t0, 'browser-1')], initialState({ never: [{ kind: 'host', id: 'zoom.us', label: 'zoom.us' }] }));
    expect(decide(s, t0 + 3000).offer).toBeNull();
  });
  it('the master switch removes every surface: offer, glyph, calendar line', () => {
    const s = run([{ type: 'calendar', now: t0, events: [ev()] }, meta(t0), sig(t0, 'browser-1')], initialState({ enabled: false }));
    const d = decide(s, t0 + 3000);
    expect(d).toMatchObject({ offer: null, surface: null, receipt: null, glyphs: {}, calendarLine: null, hint: null });
  });
});

describe('never while a meeting exists', () => {
  it.each([false])('no offer when the recorder is busy (idle=%s)', idle => {
    const s = meetOn([env({ recorderIdle: idle })]);
    const d = decide(s, t0 + 5000);
    expect(d.offer).toBeNull();
    expect(d.calendarLine).toBeNull();
  });
  it('an offer pending when the meeting starts is withdrawn', () => {
    let s = meetOn();
    expect(decide(s, t0 + 3000).offer).not.toBeNull();
    s = reduce(s, env({ recorderIdle: false }, t0 + 3100));
    expect(decide(s, t0 + 3200).offer).toBeNull();
  });
});

describe('calendar alone (design 3.5)', () => {
  const at = (now: number) => decide(run([{ type: 'calendar', now: t0, events: [ev()] }]), now);
  it('shows from 2 minutes before to 10 minutes after the start, and never offers', () => {
    expect(at(t0 - T.calBeforeMs - 1).calendarLine).toBeNull();
    expect(at(t0 - T.calBeforeMs).calendarLine?.event.title).toBe('Acme renewal sync');
    expect(at(t0 + T.calAfterMs - 1).calendarLine).not.toBeNull();
    expect(at(t0 + T.calAfterMs).calendarLine).toBeNull();
    expect(at(t0).offer).toBeNull();
  });
  it('an event without a call link says nothing', () => {
    expect(decide(run([{ type: 'calendar', now: t0, events: [ev({ hasCallLink: false })] }]), t0).calendarLine).toBeNull();
  });
  it('the line gives way to an offer', () => {
    const s = run([{ type: 'calendar', now: t0, events: [ev()] }, meta(t0), sig(t0, 'browser-1')]);
    expect(decide(s, t0 + 3000).calendarLine).toBeNull();
  });
  it('Record pre-fills title and people from the event and keeps the owner\'s sides', () => {
    expect(prefillForEvent(ev())).toMatchObject({ heading: 'Acme renewal sync', sub: 'From your calendar', detected: false, binding: null });
  });
  it('wakes at the window edges', () => {
    const s = run([{ type: 'calendar', now: t0 - 3_600_000, events: [ev()] }]);
    expect(nextWakeAt(s, t0 - 3_600_000)).toBe(t0 - T.matchMs);
  });
});

describe('Start handoff', () => {
  it('a call with no event: "New meeting" over the call line; title from the cleaned tab title', () => {
    const d = decide(meetOn(), t0 + 3000);
    expect(prefillForOffer(d.offer!)).toMatchObject({ heading: 'New meeting', sub: 'Google Meet call', title: 'Standup', people: [], detected: true, binding: { kind: 'tab', webviewId: 'browser-1', host: 'meet.google.com' } });
  });
  it('a meeting code as the title leaves the automatic title', () => {
    const s = run([env({}), meta(t0, 'browser-1', MEET, 'Meet - abc-defg-hij'), sig(t0, 'browser-1')]);
    expect(prefillForOffer(decide(s, t0 + 3000).offer!).title).toBeNull();
  });
  it('the first offer ever carries the "this Mac only" wording', () => {
    const d = decide(meetOn(), t0 + 3000);
    expect(d.firstOffer).toBe(true);
    expect(offerCaption(d.offer!, true)).toBe('Looks at this Mac only. Not recording yet.');
    expect(offerCaption(d.offer!, false)).toBe('Not recording yet');
    expect(decide(reduce(meetOn(), { type: 'config', now: t0, config: { offerSeen: true } }), t0 + 3000).firstOffer).toBe(false);
  });
});

describe('the binding and the end of the call (tech 2.5)', () => {
  const live = (extra: Action[] = []) => run([
    env({ buildVisible: true, activeWebviewId: 'browser-1' }), meta(t0), sig(t0, 'browser-1'),
    { type: 'bind', now: t0 + 3000, binding: { kind: 'tab', webviewId: 'browser-1', host: 'meet.google.com' } },
    env({ recorderIdle: false, panelVisible: true }, t0 + 3000), ...extra,
  ]);
  it('the bound tab carries the notes glyph for the whole meeting', () => {
    expect(decide(live(), t0 + 4000).glyphs).toEqual({ 'browser-1': 'notes' });
    expect(glyphTooltip('notes')).toBe('Notes are being taken on this call');
    expect(glyphTooltip('call')).toBe('A call is using the microphone');
  });
  it('a call that left the microphone (`ended`, after Rust\'s 8 s grace) shows "the call looks over" at once; nothing ends', () => {
    const s = live([gone(t0 + 60_000, 'browser-1', 'ended')]);
    const d = decide(s, t0 + 60_000);
    expect(d.hint).toEqual({ code: 'call-over' });
    expect(d.endMeeting).toBe(false);
    expect(CALL_OVER_LINE).toBe('The call looks over. End the meeting when you are ready.');
  });
  it('an app lets go of the microphone: the hint after 4 s', () => {
    let s = run([{ type: 'apps', now: t0, apps: [{ bundleId: 'us.zoom.xos', name: 'Zoom', browser: false }] },
      { type: 'bind', now: t0 + 3000, binding: { kind: 'app', bundleId: 'us.zoom.xos', name: 'Zoom' } }, env({ recorderIdle: false }, t0 + 3000)]);
    s = reduce(s, { type: 'apps', now: t0 + 30_000, apps: [] });
    expect(decide(s, t0 + 33_999).hint).toBeNull();
    expect(decide(s, t0 + 34_000).hint).toEqual({ code: 'call-over' });
  });
  it('the call returning clears the hint', () => {
    let s = live([gone(t0 + 60_000, 'browser-1', 'ended')]);
    expect(decide(s, t0 + 70_000).hint).not.toBeNull();
    s = reduce(s, sig(t0 + 71_000, 'browser-1'));
    expect(decide(s, t0 + 71_500).hint).toBeNull();
  });
  it('a meeting that never saw its call on the microphone is never hinted or ended', () => {
    let s = run([env({ recorderIdle: false, panelVisible: true }), { type: 'bind', now: t0, binding: { kind: 'tab', webviewId: 'browser-7', host: null } }]);
    expect(decide(s, t0 + 120_000).hint).toBeNull();
    s = reduce(s, { type: 'tabClosed', now: t0 + 130_000, webviewId: 'browser-7' });
    expect(decide(s, t0 + 140_000)).toMatchObject({ hint: null, endMeeting: false });
    expect(decide(run([env({ recorderIdle: false })]), t0 + 120_000).hint).toBeNull(); // no binding at all
  });
  it('closing the bound tab: 8 s countdown, one update per second, then it ends', () => {
    const c = t0 + 100_000;
    let s = live([sig(c - 1000, 'browser-1'), gone(c, 'browser-1', 'closed'), { type: 'tabClosed', now: c, webviewId: 'browser-1' }]);
    expect(decide(s, c).hint).toEqual({ code: 'tab-closed', seconds: 8 });
    expect(countdownLine(8)).toBe('The call tab was closed. Ending the meeting in 8 seconds.');
    expect(countdownLine(1)).toBe('The call tab was closed. Ending the meeting in 1 second.');
    expect(decide(s, c + 999).hint).toEqual({ code: 'tab-closed', seconds: 8 });
    expect(decide(s, c + 1000).hint).toEqual({ code: 'tab-closed', seconds: 7 });
    expect(decide(s, c + 7500).hint).toEqual({ code: 'tab-closed', seconds: 1 });
    expect(decide(s, c + 7999).endMeeting).toBe(false);
    expect(decide(s, c + 8000)).toMatchObject({ endMeeting: true, hint: null });
    expect(nextWakeAt(s, c)).toBe(c + 1000);
    s = reduce(s, { type: 'endIssued', now: c + 8000 });
    expect(decide(s, c + 8001).endMeeting).toBe(false);
  });
  it('a call-over hint does not compete with the countdown', () => {
    const c = t0 + 100_000;
    const s = live([gone(c, 'browser-1', 'closed'), { type: 'tabClosed', now: c, webviewId: 'browser-1' }]);
    expect(decide(s, c + 3000).hint?.code).toBe('tab-closed'); // never the other line beside it
  });
  it('Keep recording drops the binding for good: nothing ends, no hint', () => {
    const c = t0 + 100_000;
    let s = live([{ type: 'tabClosed', now: c, webviewId: 'browser-1' }]);
    s = reduce(s, { type: 'keep', now: c + 2000 });
    const d = decide(s, c + 60_000);
    expect(d).toMatchObject({ hint: null, endMeeting: false });
    expect(d.glyphs).toEqual({ 'browser-1': 'call' }); // no longer "notes are being taken": it is bound to nothing
  });
  it('the line leaving the screen after the first second drops the close: it never ends the meeting unseen', () => {
    const c = t0 + 100_000;
    let s = live([gone(c, 'browser-1', 'closed'), { type: 'tabClosed', now: c, webviewId: 'browser-1' }]);
    expect(decide(s, c).hint?.seconds).toBe(8);
    s = reduce(s, env({ panelVisible: false }, c + 3000));
    expect(decide(s, c + 3000).hint).toBeNull();
    expect(decide(s, c + 60_000).endMeeting).toBe(false);
    s = reduce(s, env({ panelVisible: true }, c + 61_000));
    expect(decide(s, c + 61_000).hint).toEqual({ code: 'call-over' }); // not a countdown
    expect(decide(s, c + 120_000).endMeeting).toBe(false);
  });
  it('REGRESSION: a close the owner could not see (panel covered) never ends the meeting, even 30 minutes later when the dock opens', () => {
    const c = t0 + 100_000;
    let s = live([env({ panelVisible: false }, c - 1), gone(c, 'browser-1', 'closed'), { type: 'tabClosed', now: c, webviewId: 'browser-1' }]);
    expect(decide(s, c + 500).hint).toBeNull();
    s = reduce(s, { type: 'tick', now: c + T.seeMs + 10 });
    expect(s.watch.tabClosedAt).toBeNull(); // dropped, not kept waiting
    const later = c + 30 * 60_000;
    s = reduce(s, env({ panelVisible: true }, later));
    const d = decide(s, later);
    expect(d.hint?.code).not.toBe('tab-closed');
    expect(decide(s, later + 20_000).endMeeting).toBe(false);
    expect(d.hint).toEqual({ code: 'call-over' });
  });
  it('a panel that becomes readable within the first second still gets the countdown', () => {
    const c = t0 + 100_000;
    let s = live([env({ panelVisible: false }, c - 1), gone(c, 'browser-1', 'closed'), { type: 'tabClosed', now: c, webviewId: 'browser-1' }]);
    s = reduce(s, env({ panelVisible: true }, c + 600));
    expect(decide(s, c + 600).hint?.seconds).toBe(8);
  });
  it('the countdown starts the moment the panel appears, not at the next tick (stored at once)', () => {
    const c = t0 + 100_000;
    let s = live([env({ panelVisible: false }, c - 1), gone(c, 'browser-1', 'closed'), { type: 'tabClosed', now: c, webviewId: 'browser-1' }]);
    s = reduce(s, env({ panelVisible: true }, c + 600));
    expect(s.watch.countdownFrom).toBe(c + 600);
  });
  it('never-listed calls are not bound by a hand-pressed Start', () => {
    const s = run([meta(t0), sig(t0)], initialState({ never: [{ kind: 'host', id: 'meet.google.com', label: 'meet.google.com' }] }));
    expect(reduce(s, { type: 'bindRecent', now: t0 + 3000 }).binding).toBeNull();
    const a = run([{ type: 'apps', now: t0, apps: [{ bundleId: 'us.zoom.xos', name: 'Zoom', browser: false }] }], initialState({ never: [{ kind: 'app', id: 'us.zoom.xos', label: 'Zoom' }] }));
    expect(reduce(a, { type: 'bindRecent', now: t0 + 3000 }).binding).toBeNull();
  });
  it('a tab that vanishes any other way is not a close: only the call-over line, after the grace', () => {
    const s = live([gone(t0 + 60_000, 'browser-1', 'gone')]);
    expect(decide(s, t0 + 60_000 + T.tabGraceMs - 1).hint).toBeNull();
    const d = decide(s, t0 + 60_000 + T.tabGraceMs);
    expect(d.hint).toEqual({ code: 'call-over' });
    expect(d.endMeeting).toBe(false);
  });
  it('closing a tab that is not the bound one does nothing', () => {
    const s = live([{ type: 'tabClosed', now: t0 + 5000, webviewId: 'browser-2' }]);
    expect(decide(s, t0 + 20_000).hint).toBeNull();
  });
  it('Start pressed by hand binds to the call on the microphone in the last 6 s, else to nothing', () => {
    let s = meetOn();
    s = reduce(s, sig(t0 + 10_000, 'browser-1', 'none', 'none', t0));
    expect(reduce(s, { type: 'bindRecent', now: t0 + 15_000 }).binding).toMatchObject({ kind: 'tab', webviewId: 'browser-1' });
    expect(reduce(s, { type: 'bindRecent', now: t0 + 16_001 }).binding).toBeNull();
    expect(reduce(initialState(), { type: 'bindRecent', now: t0 }).binding).toBeNull();
  });
  it('a hand-pressed Start does not bind to a page that merely listens', () => {
    const s = run([meta(t0, 'browser-1', 'https://example.com/', 'x'), sig(t0, 'browser-1')]);
    expect(reduce(s, { type: 'bindRecent', now: t0 + 3000 }).binding).toBeNull();
  });
  it('unbinding when the meeting is over clears the glyph and the timeline', () => {
    const s = reduce(live(), { type: 'unbind', now: t0 + 9000 });
    expect(s.binding).toBeNull();
  });
});

describe('words and the live panel', () => {
  it('the panel counts as on screen only where the owner can read it', () => {
    expect(panelVisibleFor({ live: true, docked: true, browserOnScreen: true, documentVisible: true })).toBe(true);
    expect(panelVisibleFor({ live: true, docked: false, browserOnScreen: true, documentVisible: true })).toBe(false); // under the native browser
    expect(panelVisibleFor({ live: true, docked: false, browserOnScreen: false, documentVisible: true })).toBe(true);
    expect(panelVisibleFor({ live: true, docked: true, browserOnScreen: true, documentVisible: false })).toBe(false);
    expect(panelVisibleFor({ live: false, docked: true, browserOnScreen: false, documentVisible: true })).toBe(false);
  });
  it('the declined line', () => { expect(DECLINED_LINE).toBe('Okay, not this call.'); });
  it('the next wake is the earliest of the qualify moment, the let-go and the receipt', () => {
    const s = meetOn();
    expect(nextWakeAt(s, t0)).toBe(t0 + T.qualifyMs);
    expect(nextWakeAt(initialState(), t0)).toBeNull();
  });
});

describe('review fixes (hosts, titles, events, focus)', () => {
  it('Teams on its new host is a known call host, by name', () => {
    expect(classifyUrl('https://teams.cloud.microsoft/v2/')).toMatchObject({ known: true, name: 'Teams' });
    expect(classifyUrl('https://teams.live.com/meet/1')).toMatchObject({ known: true, name: 'Teams' });
  });
  it('an unknown host with the microphone and a call-link event for ANOTHER host is still offered (the link host cannot be compared)', () => {
    const s = run([env({}), meta(t0, 'browser-1', 'https://calls.acme.example/room', 'Page'), { type: 'calendar', now: t0, events: [ev({ callHost: 'zoom.us' })] }, sig(t0)]);
    expect(decide(s, t0 + 2000).offer?.line1).toBe('Acme renewal sync');
  });
  it('an event without a call link never lends its title or people', () => {
    const s = run([env({}), meta(t0), { type: 'calendar', now: t0, events: [ev({ hasCallLink: false, callHost: null })] }, sig(t0)]);
    const o = decide(s, t0 + 2000).offer!;
    expect(o.line1).toBe('Google Meet call');
    expect(prefillForOffer(o).people).toEqual([]);
  });
  it('strips control and bidi characters from a page title', () => {
    expect(cleanTabTitle('Stand\u202eup\u200b \u0007- Google Meet', 'meet.google.com')).toBe('Stand up');
    expect(cleanTabTitle('\u202e\u2066', 'meet.google.com')).toBeNull();
  });
  it('Permagent not in front falls back to the rail until the menu bar exists, and never to an unrendered surface', () => {
    const s = meetOn([env({ appFrontmost: false })]);
    expect(decide(s, t0 + 3000).surface).toBe('rail-block');
    const d = reduce(s, { type: 'dismiss', now: t0 + 3000, offer: decide(s, t0 + 3000).offer! });
    expect(decide(d, t0 + 3001).receipt?.surface).toBe('rail-block');
  });
  it('a Build that is not on screen gives the rail, not the hidden browser\'s strip (REGRESSION)', () => {
    const s = meetOn([env({ buildVisible: false })]);
    expect(decide(s, t0 + 3000).surface).toBe('rail-block');
  });
});
