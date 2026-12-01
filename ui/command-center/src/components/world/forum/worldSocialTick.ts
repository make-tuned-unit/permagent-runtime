import type { Camera } from 'three';
import { getReduceMotion } from '../../../styles/tokens';
import { getWorldAmbientCached } from './agentAmbient';
import { advanceHabitatSocial } from './habitatSocial';

export interface WorldSocialTick {
  dt: number;
  active: boolean;
  conversation: boolean;
  liveWorking: ReadonlySet<string>;
  following: string | null;
  directing: string | null;
  voiceBusy: boolean;
  camera?: Pick<Camera, 'projectionMatrix' | 'matrixWorldInverse'>;
}

/** The World's one group scheduler tick: real inputs plus the owner's ambient switch (off cancels strolls). */
export function tickWorldSocial(t: WorldSocialTick): void {
  advanceHabitatSocial({ ...t, reducedMotion: getReduceMotion(), ambient: getWorldAmbientCached() });
}
