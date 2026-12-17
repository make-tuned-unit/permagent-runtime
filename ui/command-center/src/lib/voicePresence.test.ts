import { describe, expect, it } from 'vitest';
import { departureDirection, INITIAL_PRESENCE, presenceReducer, showPresenceOrb } from './voicePresence';
import { departureFrame, returnFrame } from './henryDeparture';

const depart = (s = INITIAL_PRESENCE) => presenceReducer(s, { type: 'depart', direction: 'right', fadeOnly: false, now: 1 });

describe('voice presence state machine', () => {
  it('runs seated -> departing -> away -> returning -> seated', () => {
    let s = depart();
    expect(s.phase).toBe('departing');
    s = presenceReducer(s, { type: 'departed' });
    expect(s.phase).toBe('away');
    s = presenceReducer(s, { type: 'return', now: 2 });
    expect(s.phase).toBe('returning');
    s = presenceReducer(s, { type: 'returned' });
    expect(s.phase).toBe('world_seated');
  });
  it('never restarts a float in flight and settles if World returns early', () => {
    const d = depart();
    expect(presenceReducer(d, { type: 'depart', direction: 'left', fadeOnly: true, now: 9 })).toBe(d);
    expect(presenceReducer(d, { type: 'return', now: 3 }).phase).toBe('world_seated');
  });
  it('a failed nav resets to seated', () => {
    expect(presenceReducer(depart(), { type: 'reset' }).phase).toBe('world_seated');
  });
  it('picks the side by tab order', () => {
    expect(departureDirection('build')).toBe('right');
    expect(departureDirection('chat')).toBe('left');
  });
  it('orb shows exactly when voice is live and no other surface shows a voice control', () => {
    const live = { voiceLive: true, phase: 'away' as const, worldConversation: false, chatOrbVisible: false };
    expect(showPresenceOrb(live)).toBe(true);
    expect(showPresenceOrb({ ...live, phase: 'world_seated' })).toBe(true); // World open but not seated, dock closed
    expect(showPresenceOrb({ ...live, voiceLive: false })).toBe(false);
    // 'returning' is cleared by a timer that can be cancelled on unmount; it must never hide the only control.
    expect(showPresenceOrb({ ...live, phase: 'returning' })).toBe(true);
    expect(showPresenceOrb({ ...live, phase: 'returning', worldConversation: true })).toBe(false); // seated return is covered
    expect(showPresenceOrb({ ...live, chatOrbVisible: true })).toBe(false); // dock orb
    expect(showPresenceOrb({ ...live, worldConversation: true })).toBe(false); // seated at the table
    expect(showPresenceOrb({ ...live, floatShown: true })).toBe(false); // the widget has the mic button
    expect(showPresenceOrb({ ...live, chatWindowOpen: true })).toBe(false); // popped-out chat has its own
    expect(showPresenceOrb({ ...live, surfaceShown: true })).toBe(false); // dock composer / chat panel
  });
});

describe('henry departure curves', () => {
  it('ends invisible and more than a metre off', () => {
    const f = departureFrame(10_000, 'right', false);
    expect(f.opacity).toBe(0);
    expect(Math.hypot(f.x, f.y)).toBeGreaterThan(1);
  });
  it('reduced motion is a fade with no translate', () => {
    const f = departureFrame(75, 'left', true);
    expect(f.x).toBe(0); expect(f.y).toBe(0);
    expect(f.opacity).toBeGreaterThan(0); expect(f.opacity).toBeLessThan(1);
    expect(departureFrame(150, 'left', true).opacity).toBe(0);
  });
  it('return mirrors the departure edge', () => {
    expect(returnFrame(0, 'left', false).x).toBeLessThan(0);
    const done = returnFrame(1000, 'left', false);
    expect(Math.abs(done.x) + Math.abs(done.y)).toBe(0);
    expect(done).toMatchObject({ scale: 1, opacity: 1 });
  });
});
