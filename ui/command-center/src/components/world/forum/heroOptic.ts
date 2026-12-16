import type { AgentPose } from './agentPose';
import { OPTIC_FLAG, type AgentOptic } from '../shared/agentLook';
import { Color } from 'three';

/**
 * Pure face-pose mapping for the opt-in v4 pivot optic renderer.
 * The motion contract stays frozen: blink/glance arrive through eyesY/eyesX,
 * and speech visibility is conservatively inferred from the existing mouth
 * half-height (the closed viseme is .004 m; open visemes start at .012 m).
 */
export interface OpticPose {
  eyeX: number;
  eyeY: number;
  lids: [number, number];
  voice: { visible: boolean; x: number; y: number; w: number; h: number };
  hue: string;
  intensity: number;
}

export function opticPose(
  pose: Pick<AgentPose, 'eyesX' | 'eyesY' | 'mouth'>,
  optic: AgentOptic,
  hue: string,
  intensity: number,
  voiceCenter: { x: number; y: number } = { x: 0, y: -0.095 },
  allowVoice = false,
  out?: OpticPose,
): OpticPose {
  const eyeY = Number.isFinite(pose.eyesY) ? Math.max(0, pose.eyesY) : 1;
  const leftRestLid = Array.isArray(optic.lidRest) ? optic.lidRest[0] ?? 0 : optic.lidRest;
  const rightRestLid = Array.isArray(optic.lidRest) ? optic.lidRest[1] ?? 0 : optic.lidRest;
  const h = Number.isFinite(pose.mouth.h) ? Math.max(0, pose.mouth.h) : 0;
  const w = Number.isFinite(pose.mouth.w) ? Math.max(0, pose.mouth.w) : 0;
  const result = out ?? { eyeX: 0, eyeY: 1, lids: [0, 0] as [number, number], voice: { visible: false, x: 0, y: -0.095, w: 0, h: 0 }, hue, intensity: 0 };
  result.eyeX = Number.isFinite(pose.eyesX) ? pose.eyesX : 0;
  result.eyeY = eyeY;
  result.lids[0] = Math.min(1, Math.max(0, leftRestLid));
  result.lids[1] = Math.min(1, Math.max(0, rightRestLid));
  result.voice.visible = allowVoice && h > 0.008;
  result.voice.x = voiceCenter.x; result.voice.y = voiceCenter.y; result.voice.w = w; result.voice.h = h;
  result.hue = hue;
  result.intensity = (Number.isFinite(intensity) ? Math.max(0, intensity) : 0)
      * ((optic.flags & OPTIC_FLAG.blinkDim) !== 0 ? 0.3 + 0.7 * Math.min(1, eyeY) : 1);
  return result;
}

export const OPTIC_SHAPE_ID = {
  pill: 0, round: 1, slit: 2, square: 3, ring: 4,
  band: 5, triad: 6, grid: 7, ringFill: 8, orbit: 9,
} as const;

export interface OpticUniformValues {
  shape: number;
  eye: [number, number, number, number]; // half width, half height, center separation, slant
  style: [number, number, number, number]; // ring width, pupil radius, corner radius ratio, brow cut
  flags: [number, number, number, number]; // flag bits, magnify (deferred), working pupil (deferred), left rest lid
  extraA: [number, number, number, number]; // beam y/half/thickness, dot x
  extraB: [number, number, number, number]; // dot y/radius, orbit radius/dot radius
  extraC: [number, number, number, number]; // orbit phase, grid pixel size, grid gap, band half-width
  extraD: [number, number, number, number]; // band half-height, left/right rest fill
}

/** Static shape data from the full identity row; no lossy instanced vec4 ABI. */
export function opticUniformValues(optic: AgentOptic): OpticUniformValues {
  const dot = optic.extra?.dot ?? [0, 0, 0.007];
  const orbit = optic.extra?.orbit ?? [0.05, 0.03, 0];
  const grid = optic.extra?.grid ?? { px: 0.03, gap: 0.01 };
  const fill = optic.extra?.fill ?? [0.5, 0.5];
  const lids: [number, number] = Array.isArray(optic.lidRest)
    ? [optic.lidRest[0] ?? 0, optic.lidRest[1] ?? 0]
    : [optic.lidRest, optic.lidRest];
  return {
    shape: OPTIC_SHAPE_ID[optic.shape],
    eye: [optic.w, optic.h, optic.x, optic.slant],
    style: [optic.ring ?? 0.01, optic.pupil ?? 0, optic.extra?.corner ?? 0.2, optic.extra?.browCut ?? 0],
    flags: [optic.flags, optic.extra?.magnify ?? 1, optic.extra?.pupilWorking ?? 0, lids[0]],
    extraA: [optic.extra?.beamY ?? 0.045, optic.extra?.beamHalf ?? 0.12, optic.extra?.beamThickness ?? 0.003, dot[0]],
    extraB: [dot[1], dot[2], orbit[0], orbit[1]],
    extraC: [orbit[2], grid.px, grid.gap, optic.extra?.band?.[0] ?? optic.w],
    // The working endpoint is deliberately deferred so the shader slice keeps
    // the old heroEyeColor/heroEyeIntensity state contract.
    // The v2 design intentionally makes the left Grower ring hollow; the
    // old interim CanvasTexture showed a quarter fill on that side.
    extraD: [optic.extra?.band?.[1] ?? optic.h, 0, fill[0], lids[1]],
  };
}

/** y boundary of a bottom-up fill inside a ring: -r empty, 0 half, +r full. */
export function opticFillBoundary(radius: number, level: number): number {
  return -radius + 2 * radius * Math.min(1, Math.max(0, Number.isFinite(level) ? level : 0));
}

/** Center of one cell in the identity grid's designed 4-column × 2-row layout. */
export function opticGridCellCenter(col: number, row: number, px: number, gap: number): [number, number] {
  return [(col - 1.5) * (px + gap), (0.5 - row) * (px + gap)];
}

export interface OpticShaderBinding {
  greet?(active: boolean, dt: number, reduced: boolean): void;
  updatePose(pose: Pick<AgentPose, 'eyesX' | 'eyesY' | 'mouth'>): void;
  updateState(hue: string, intensity: number): void;
}

const OPTIC_GLSL = /* glsl */ `
varying vec2 vAgentFaceXY;
uniform vec4 uAgentOpticEye;
uniform vec4 uAgentOpticStyle;
uniform vec4 uAgentOpticFlags;
uniform float uAgentOpticShape;
uniform vec4 uAgentOpticExtraA;
uniform vec4 uAgentOpticExtraB;
uniform vec4 uAgentOpticExtraC;
uniform vec4 uAgentOpticExtraD;
uniform float uAgentOpticPoseEyeX;
uniform float uAgentOpticPoseEyeY;
uniform float uAgentOpticLidLeft;
uniform float uAgentOpticLidRight;
uniform vec4 uAgentOpticVoice;
uniform float uAgentOpticVoiceVisible;
uniform vec3 uAgentOpticHue;
uniform float uAgentOpticIntensity;
float agentSdRoundBox(vec2 p, vec2 b, float r) {
  vec2 q = abs(p) - b + vec2(r);
  return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}
float agentSdCircle(vec2 p, float r) { return length(p) - r; }
float agentAa(float d) { float w = max(fwidth(d), 0.00035); return 1.0 - smoothstep(-w, w, d); }
float agentRing(float d, float halfWidth) { float w = max(fwidth(d), 0.00035); return 1.0 - smoothstep(halfWidth - w, halfWidth + w, abs(d)); }
float agentFlag(float bit) { return mod(floor(uAgentOpticFlags.x / bit), 2.0); }
float agentEyeShape(vec2 p, float rightEye) {
  // Reader magnification and working-only pupil/fill changes are deferred;
  // this opt-in increment reproduces neutral identity glyphs plus pose.
  float w = uAgentOpticEye.x;
  float h = uAgentOpticEye.y;
  float r = min(w, h);
  float d = 1e4;
  float fill = 0.0;
  if (uAgentOpticEye.w != 0.0) {
    float a = -uAgentOpticEye.w;
    p = mat2(cos(a), -sin(a), sin(a), cos(a)) * p;
  }
  p.y /= max(0.04, uAgentOpticPoseEyeY);
  if (uAgentOpticStyle.x > 0.0) {
    // shape-specific rings below use the authored physical ring width
  }
  float lid = rightEye > 0.5 ? uAgentOpticLidRight : uAgentOpticLidLeft;
  float lidEdge = h - 2.0 * h * lid;
  if (lid > 0.0 && p.y > lidEdge) return 0.0;
  float shape = uAgentOpticShape;
  // Shape ids are the stable numeric order in OPTIC_SHAPE_ID.
  if (shape < 0.5) {
    d = agentSdRoundBox(p, vec2(w, h), min(w, h));
    fill = agentAa(d);
  } else if (shape < 1.5) {
    d = agentSdCircle(p, r);
    fill = agentAa(d);
    if (uAgentOpticStyle.y > 0.0) fill *= 1.0 - agentAa(agentSdCircle(p, r * uAgentOpticStyle.y));
  } else if (shape < 2.5) {
    d = agentSdRoundBox(p, vec2(w, h * 0.35), h * 0.35);
    fill = agentAa(d);
  } else if (shape < 3.5) {
    d = agentSdRoundBox(p, vec2(w, h), min(w, h) * uAgentOpticStyle.z);
    fill = agentAa(d);
  } else if (shape < 4.5) {
    d = agentSdCircle(p, r);
    fill = agentRing(d, max(uAgentOpticStyle.x * 0.5, 0.001));
    float pupil = uAgentOpticStyle.y;
    if (pupil > 0.0) fill = max(fill, agentAa(agentSdCircle(p, pupil)));
    if (uAgentOpticStyle.w > 0.0) {
      float innerX = rightEye > 0.5 ? -p.x : p.x;
      if (innerX > r * (0.72 - uAgentOpticStyle.w) && p.y > r * 0.18) fill = 0.0;
    }
  } else if (shape < 5.5) {
    d = agentSdRoundBox(p, vec2(w, h), min(uAgentOpticExtraC.w, min(h, w)));
    fill = agentAa(d);
  } else if (shape < 6.5) {
    float dotR = max(0.001, r * 0.55);
    d = min(agentSdCircle(p - vec2(-dotR * 1.5, 0.0), dotR), min(agentSdCircle(p, dotR), agentSdCircle(p - vec2(dotR * 1.5, 0.0), dotR)));
    fill = agentAa(d);
  } else if (shape < 7.5) {
    float px = max(0.003, uAgentOpticExtraC.y);
    float gap = max(0.001, uAgentOpticExtraC.z);
    for (int row = 0; row < 2; row++) for (int col = 0; col < 4; col++) {
      vec2 cellCenter = vec2((float(col) - 1.5) * (px + gap), (0.5 - float(row)) * (px + gap));
      vec2 cell = p - cellCenter;
      float rowGate = 1.0;
      if (agentFlag(16.0) > 0.5) {
        float threshold = row == 0 ? 0.72 : 0.48;
        rowGate = smoothstep(threshold, threshold + 0.18, uAgentOpticPoseEyeY);
      }
      fill = max(fill, agentAa(agentSdRoundBox(cell, vec2(px * 0.5), px * 0.16)) * rowGate);
    }
  } else if (shape < 8.5) {
    d = agentSdCircle(p, r);
    fill = agentRing(d, max(uAgentOpticStyle.x * 0.5, 0.001));
    if (rightEye > 0.5) {
      float level = clamp(uAgentOpticExtraD.z, 0.0, 1.0);
      float bottomFillBoundary = -r + 2.0 * r * level;
      float fillSd = max(agentSdCircle(p, r), p.y - bottomFillBoundary);
      fill = max(fill, agentAa(fillSd));
    }
  } else {
    d = agentSdCircle(p, r);
    fill = agentRing(d, max(uAgentOpticStyle.x * 0.5, 0.001));
    float phase = uAgentOpticExtraC.x * 6.28318530718;
    vec2 orbitCenter = vec2(cos(phase), sin(phase)) * uAgentOpticExtraB.z;
    fill = max(fill, agentAa(agentSdCircle(p - orbitCenter, max(uAgentOpticExtraB.w, 0.001))));
  }
  return fill;
}
float agentOpticCoverage(vec2 faceXY) {
  float coverage = 0.0;
  float eyeX = uAgentOpticEye.z;
  float y = 0.03;
  if (uAgentOpticShape > 4.5 && uAgentOpticShape < 5.5) {
    // Watcher: the wide band stays centered; only its tracking dot glances.
    coverage = agentEyeShape(faceXY - vec2(0.0, y), 0.0);
    float tracker = agentSdCircle(faceXY - vec2(uAgentOpticPoseEyeX, y), max(uAgentOpticExtraB.y, 0.001));
    coverage = max(coverage, agentAa(tracker));
  } else if (eyeX > 0.001) {
    coverage = max(coverage, agentEyeShape(faceXY - vec2(-eyeX + uAgentOpticPoseEyeX, y), 0.0));
    coverage = max(coverage, agentEyeShape(faceXY - vec2( eyeX + uAgentOpticPoseEyeX, y), 1.0));
  } else {
    coverage = agentEyeShape(faceXY - vec2(uAgentOpticPoseEyeX, y), 1.0);
  }
  if (agentFlag(1.0) > 0.5) {
    float beam = agentSdRoundBox(faceXY - vec2(0.0, -uAgentOpticExtraA.x), vec2(uAgentOpticExtraA.y, uAgentOpticExtraA.z), uAgentOpticExtraA.z);
    coverage = max(coverage, agentAa(beam));
  }
  if (agentFlag(2.0) > 0.5) {
    float dot = agentSdCircle(faceXY - vec2(uAgentOpticExtraA.w, uAgentOpticExtraB.x), max(uAgentOpticExtraB.y, 0.001));
    coverage = max(coverage, agentAa(dot));
  }
  if (uAgentOpticVoiceVisible > 0.5) {
    float voice = agentSdRoundBox(faceXY - uAgentOpticVoice.xy, vec2(uAgentOpticVoice.z, uAgentOpticVoice.w), min(uAgentOpticVoice.z, uAgentOpticVoice.w));
    coverage = max(coverage, agentAa(voice));
  }
  return coverage;
}
`;

/** Patch an already-owned v4 Faceplate material. One cache key/program serves all identities. */
export function patchAgentOpticMaterial(
  material: import('three').MeshPhysicalMaterial,
  optic: AgentOptic,
  initial: OpticPose,
  allowVoice = false,
): OpticShaderBinding {
  const data = opticUniformValues(optic);
  const uniforms = {
    uAgentOpticShape: { value: data.shape },
    uAgentOpticEye: { value: [...data.eye] },
    uAgentOpticStyle: { value: [...data.style] },
    uAgentOpticFlags: { value: [...data.flags] },
    uAgentOpticExtraA: { value: [...data.extraA] },
    uAgentOpticExtraB: { value: [...data.extraB] },
    uAgentOpticExtraC: { value: [...data.extraC] },
    uAgentOpticExtraD: { value: [...data.extraD] },
    uAgentOpticPoseEyeX: { value: initial.eyeX },
    uAgentOpticPoseEyeY: { value: initial.eyeY },
    uAgentOpticLidLeft: { value: initial.lids[0] },
    uAgentOpticLidRight: { value: initial.lids[1] },
    uAgentOpticVoice: { value: [initial.voice.x, initial.voice.y, initial.voice.w, initial.voice.h] },
    uAgentOpticVoiceVisible: { value: initial.voice.visible ? 1 : 0 },
    uAgentOpticHue: { value: new Color(initial.hue) },
    uAgentOpticIntensity: { value: initial.intensity },
  } as Record<string, { value: any }>;
  material.onBeforeCompile = (shader) => {
    for (const [key, uniform] of Object.entries(uniforms)) shader.uniforms[key] = uniform;
    shader.vertexShader = shader.vertexShader
      .replace('#include <common>', '#include <common>\nvarying vec2 vAgentFaceXY;')
      .replace('#include <begin_vertex>', '#include <begin_vertex>\nvAgentFaceXY = position.xy;');
    shader.fragmentShader = shader.fragmentShader
      .replace('#include <common>', `#include <common>\n${OPTIC_GLSL}`)
      .replace('vec3 totalEmissiveRadiance = emissive;', 'vec3 totalEmissiveRadiance = emissive + uAgentOpticHue * (uAgentOpticIntensity * agentOpticCoverage(vAgentFaceXY));');
  };
  material.customProgramCacheKey = () => 'agent-optic-v1';
  const diagnostic = { version: 'agent-optic-v1', voiceVisible: initial.voice.visible };
  material.userData.agentOptic = diagnostic;
  material.emissive.set('#000000');
  material.emissiveIntensity = 0;
  material.needsUpdate = true;
  const hueUniform = uniforms.uAgentOpticHue.value as Color;
  const voiceUniform = uniforms.uAgentOpticVoice.value as number[];
  let stateHue = initial.hue;
  let stateIntensity = initial.intensity;
  let lastPose: Pick<AgentPose, 'eyesX' | 'eyesY' | 'mouth'> = { eyesX: 0, eyesY: 1, mouth: { w: 0.05, h: 0.004 } };
  const mappedPose: OpticPose = { eyeX: 0, eyeY: 1, lids: [0, 0], voice: { visible: false, x: 0, y: 0, w: 0, h: 0 }, hue: stateHue, intensity: stateIntensity };
  let lastEyesX = 0, lastEyesY = 1, lastMouthW = 0.05, lastMouthH = 0.004;
  const applyPose = () => {
    const next = opticPose(lastPose, optic, stateHue, stateIntensity, initial.voice, allowVoice, mappedPose);
    uniforms.uAgentOpticPoseEyeX.value = next.eyeX;
    uniforms.uAgentOpticPoseEyeY.value = next.eyeY;
    uniforms.uAgentOpticLidLeft.value = next.lids[0];
    uniforms.uAgentOpticLidRight.value = next.lids[1];
    voiceUniform[0] = next.voice.x; voiceUniform[1] = next.voice.y; voiceUniform[2] = next.voice.w; voiceUniform[3] = next.voice.h;
    uniforms.uAgentOpticVoiceVisible.value = next.voice.visible ? 1 : 0;
    uniforms.uAgentOpticIntensity.value = next.intensity;
    diagnostic.voiceVisible = next.voice.visible;
  };
  return {
    updatePose(pose) {
      lastPose = pose;
      const x = Number.isFinite(pose.eyesX) ? pose.eyesX : 0;
      const y = Number.isFinite(pose.eyesY) ? Math.max(0, pose.eyesY) : 1;
      const w = Number.isFinite(pose.mouth.w) ? Math.max(0, pose.mouth.w) : 0;
      const h = Number.isFinite(pose.mouth.h) ? Math.max(0, pose.mouth.h) : 0;
      if (x === lastEyesX && y === lastEyesY && w === lastMouthW && h === lastMouthH) return;
      lastEyesX = x; lastEyesY = y; lastMouthW = w; lastMouthH = h;
      applyPose();
    },
    updateState(hue, intensity) {
      stateHue = hue;
      stateIntensity = Math.max(0, intensity);
      hueUniform.set(hue);
      applyPose();
    },
  };
}

