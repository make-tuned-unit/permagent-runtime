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
  it('orb shows only while away and nothing else shows voice', () => {
    const base = { voiceLive: true, phase: 'away' as const, worldConversation: false, chatOrbVisible: false };
    expect(showPresenceOrb(base)).toBe(true);
    expect(showPresenceOrb({ ...base, chatOrbVisible: true })).toBe(false);
    expect(showPresenceOrb({ ...base, voiceLive: false })).toBe(false);
    expect(showPresenceOrb({ ...base, floatShown: true })).toBe(false); // the float widget stands in
    expect(showPresenceOrb({ ...base, phase: 'world_seated' })).toBe(false);
  });
  it('never leaves a live mic without a control: widget closed, not in World, dock orb off', () => {
    const orphan = { voiceLive: true, phase: 'world_seated' as const, worldConversation: false, chatOrbVisible: false, floatShown: false, worldPanel: false };
    expect(showPresenceOrb(orphan)).toBe(true);
    expect(showPresenceOrb({ ...orphan, floatShown: true })).toBe(false); // the widget has the mic button
    expect(showPresenceOrb({ ...orphan, chatOrbVisible: true })).toBe(false); // the dock orb has it
    expect(showPresenceOrb({ ...orphan, worldPanel: true })).toBe(false); // World's own Henry
    expect(showPresenceOrb({ ...orphan, voiceLive: false })).toBe(false);
    expect(showPresenceOrb({ ...orphan, phase: 'returning' })).toBe(false);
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
