// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { Mesh } from 'three';
import { advanceHabitatAgent, initializeHabitatAgent } from './habitatMotion';
import { debugForceAmbientStroll, getHabitatSocialCandidates, getHabitatSocialPathCommandCount, getHabitatSocialPhase, prepareHabitatSocial, resetHabitatSocial } from './habitatSocial';
import { HABITAT_STATIONS, habitatCollisionSource, stationFor } from './habitatLayout';
import { registerForumCollision } from './walkCollision';
import { getForumMotion } from './ForumInhabitants';
import { resetAmbientScheduler } from './agentAmbient';
import { tickWorldSocial } from './worldSocialTick';

const KEY = 'permagent.world.ambient';
const LEVEL_KEY = 'permagent.world.ambientLevel';
function tick(seconds: number) {
  for (let i = 0; i < Math.ceil(seconds / 0.05); i++) {
    tickWorldSocial({ dt: 0.05, active: true, conversation: false, liveWorking: new Set(), following: null, directing: null, voiceBusy: false });
    for (const station of HABITAT_STATIONS) advanceHabitatAgent(station.id, 0.05);
  }
}

describe('the World tick hands the owner ambient switch to the stroll planner', () => {
  let release: (() => void) | null = null;
  let source: ReturnType<typeof habitatCollisionSource> | null = null;
  beforeEach(() => {
    localStorage.removeItem(KEY); localStorage.removeItem(LEVEL_KEY); resetAmbientScheduler(); resetHabitatSocial();
    source = habitatCollisionSource(); release = registerForumCollision(source);
    for (const station of HABITAT_STATIONS) initializeHabitatAgent(station.id);
    prepareHabitatSocial();
  });
  afterEach(() => {
    release?.(); release = null;
    source?.traverse(o => { if (o instanceof Mesh) { o.geometry.dispose(); [o.material].flat().forEach(m => m.dispose()); } });
    source = null; resetHabitatSocial(); localStorage.removeItem(KEY); localStorage.removeItem(LEVEL_KEY); resetAmbientScheduler();
  });

  it('lively (default) lets an in-flight stroll continue', () => {
    expect(debugForceAmbientStroll('steward', getHabitatSocialCandidates()[0])).toBe(true);
    tick(2);
    expect(getHabitatSocialPhase('steward')).not.toBe('return');
    expect(getHabitatSocialPhase('steward')).not.toBe('idle');
  });

  it('off cancels an in-flight stroll through the tick and the agent walks home', () => {
    expect(debugForceAmbientStroll('steward', getHabitatSocialCandidates()[0])).toBe(true);
    tick(2);
    const before = getHabitatSocialPathCommandCount();
    localStorage.setItem(KEY, 'off'); resetAmbientScheduler();
    tick(0.1);
    expect(getHabitatSocialPhase('steward')).toBe('return');
    expect(getHabitatSocialPathCommandCount()).toBe(before + 1);
    for (let i = 0; i < 4000 && getHabitatSocialPhase('steward') !== 'idle'; i++) tick(0.05);
    expect(getHabitatSocialPhase('steward')).toBe('idle');
    const home = stationFor('steward').position, pose = getForumMotion('steward')!;
    expect(Math.hypot(pose.x - home[0], pose.z - home[2])).toBeLessThan(0.7);
  }, 120_000);
});
