import { BEAT_MS, SPRING_TOKENS } from './agentMotionTokens';

/** Signed, unitless offsets from the character's own neutral face. Lip
 * separation belongs exclusively to the speech track, even during a grin. */
const neutral = {
  curve: 0, width: 0, skew: 0,
  lids: 0, pupil: 0, gazeY: 0,
  brow: 0, slope: 0, asymmetry: 0,
};
export type FacePose = typeof neutral;
export const createFacePose = (): FacePose => ({ ...neutral });

// Positive slope raises the outer ends. Raised inner ends and lowered
// corners read as concern. A question leads with just one brow.
const expressions = {
  neutral,
  greeting:  { ...neutral, curve: 1, width: 1, lids: -.42, pupil: .35, brow: .52, slope: -.24 },
  attentive: { ...neutral, width: -.14, lids: .34, pupil: .4, brow: .32 },
  curious:   { ...neutral, width: -.66, skew: .43, lids: .34, pupil: .29, gazeY: .2, brow: .37, asymmetry: 1 },
  listening: { ...neutral, width: -.39, lids: .76, pupil: .6, brow: .72, slope: -.45, asymmetry: .25 },
  thinking:  { ...neutral, curve: -.29, width: -.85, skew: -.86, pupil: -.25, gazeY: .85, slope: .24, asymmetry: -.8 },
  speaking:  { ...neutral, lids: .12, brow: .29, asymmetry: .27 },
  emphasis:  { ...neutral, lids: .68, pupil: -.38, brow: .94, asymmetry: .36 },
  focused:   { ...neutral, curve: -.15, width: .2, lids: -.85, pupil: -.43, gazeY: -.87, brow: -.87, slope: .83 },
  studying:  { ...neutral, curve: -.13, width: -.42, skew: .42, lids: -.52, pupil: .26, gazeY: -.65, brow: -.36, asymmetry: .62 },
  concerned: { ...neutral, curve: -.86, width: -.14, lids: -.1, pupil: .38, gazeY: -.22, brow: .23, slope: -.97 },
  intent:    { ...neutral, width: .15, lids: -.23, pupil: -.12, brow: -.25, slope: .38 },
} satisfies Record<string, FacePose>;
export type FaceCue = keyof typeof expressions;
const channels = Object.keys(neutral) as (keyof FacePose)[];

/** Blend from the current face, including if interrupted mid-expression.
 * Brows and eyes lead the mouth. Snap the tail to avoid perpetual redraws.
 * Returns true while the pose needs another frame. */
export function stepFace(face: FacePose, cue: FaceCue, dt: number, snap: boolean): boolean {
  const target = expressions[cue];
  if (snap || !Number.isFinite(dt)) {
    Object.assign(face, target);
    return false;
  }
  let moving = false;
  const dtMs = Math.max(0, dt) * 1000;
  const eyes = Math.exp(-4 * dtMs / BEAT_MS.ack);
  const mouth = Math.exp(-4 * dtMs / SPRING_TOKENS.gaze.settleMs);
  for (const key of channels) {
    if (face[key] === target[key]) continue;
    const k = key === 'curve' || key === 'width' || key === 'skew' ? mouth : eyes;
    const offset = (face[key] - target[key]) * k;
    if (Math.abs(offset) < .005) face[key] = target[key];
    else { face[key] = target[key] + offset; moving = true; }
  }
  return moving;
}
