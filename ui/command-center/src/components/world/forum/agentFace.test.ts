import { describe, expect, it } from 'vitest';
import { createFacePose, stepFace, type FaceCue } from './agentFace';
import { createAgentMotion, createSignals, requestReseed, stepAgentMotion, type MotionSignals } from './agentMotionState';

const frame = 1 / 60;

function driver() {
  const motion = createAgentMotion(), signals = createSignals();
  const advance = (frames: number, patch: Partial<MotionSignals> = {}) => {
    Object.assign(signals, patch);
    for (let i = 0; i < frames; i++) {
      signals.t += frame;
      stepAgentMotion(motion, signals, frame);
    }
    return { ...motion.pose.face };
  };
  return { advance, motion };
}

describe('World facial motion', () => {
  it('greets on a fresh selection, then relaxes while still selected or seated', () => {
    const { motion, advance } = driver();
    expect(advance(1)).toEqual(createFacePose());
    expect(advance(10, { attention: 'selected' }).curve).toBeGreaterThan(.6);
    const held = advance(60);
    expect(held.curve).toBe(0);
    expect(held.lids).toBeGreaterThan(0);
    expect(motion.pose.settled).toBe(true);
    expect(advance(60, { seated: true })).toEqual(held);
    advance(1, { attention: 'none' });
    requestReseed(motion);
    expect(advance(1, { attention: 'selected' })).toEqual(held);
    expect(advance(60, { seated: false, attention: 'none' })).toEqual(createFacePose());
  });

  it('distinguishes hover, investigation and voice cues without inventing audio', () => {
    const { motion, advance } = driver();
    const hover = advance(1, { attention: 'hover' });
    const listen = advance(60, { voice: 'recording' });
    const think = advance(60, { voice: 'processing' });
    const speaking = advance(60, { voice: 'playing' });
    const accented = advance(10, { accent: { left: -.2, right: 0, pitch: .04 } });
    expect(hover.asymmetry).toBeGreaterThan(.8);
    expect(listen.lids).toBeGreaterThan(hover.lids);
    expect(think.gazeY).toBeGreaterThan(.5);
    expect(think.skew).toBeLessThan(-.5);
    expect(accented.brow).toBeGreaterThan(speaking.brow);
    expect(motion.pose.mouth.h).toBe(0);
  });

  it('only shows work and error for live sources and never celebrates a work release', () => {
    const { advance } = driver();
    const neutral = createFacePose();
    expect(advance(1, { atDeskWorking: true, workIntent: true })).toEqual(neutral);
    const focus = advance(60, { live: true, gesture: 'type' });
    expect(focus.lids).toBeLessThan(0);
    expect(focus.slope).toBeGreaterThan(0);
    const read = advance(60, { gesture: 'read' });
    expect(read.width).toBeLessThan(focus.width);
    expect(read.gazeY).toBeLessThan(0);
    expect(advance(10, { atDeskWorking: false, workIntent: false }).curve).toBeLessThanOrEqual(0);
    expect(advance(60)).toEqual(neutral);
    const concern = advance(60, { hudError: true });
    expect(concern.curve).toBeLessThan(-.6);
    expect(concern.slope).toBeLessThan(0);
    expect(advance(60, { authError: true })).toEqual(neutral);
    expect(advance(60, { authError: false, live: false })).toEqual(neutral);
  });

  it('snaps to a held pose under Reduce Motion while preserving the speech aperture', () => {
    const { advance, motion } = driver();
    advance(1);
    advance(8, { attention: 'selected' });
    const still = advance(1, { reduced: true, voice: 'playing', mouth: { w: .027, h: .027 } });
    expect(still.curve).toBe(0);
    expect(advance(100)).toEqual(still);
    expect(motion.pose.mouth).toEqual({ w: .027, h: .027 });
    expect(advance(1, { voice: 'idle', attention: 'none' })).toEqual(createFacePose());
  });

  it('blends on elapsed time and settles exactly after a mid-expression interruption', () => {
    const sample = (hz: number) => {
      const face = createFacePose();
      const step = (cue: FaceCue) => stepFace(face, cue, 1 / hz, false);
      for (let i = 0; i < hz / 10; i++) step('greeting');
      for (let i = 0; i < hz / 10; i++) step('concerned');
      const curve = face.curve;
      for (let i = 0; i < hz; i++) step('neutral');
      expect(step('neutral')).toBe(false);
      expect(face).toEqual(createFacePose());
      return curve;
    };
    expect(sample(30)).toBeCloseTo(sample(120), 6);
  });
});
