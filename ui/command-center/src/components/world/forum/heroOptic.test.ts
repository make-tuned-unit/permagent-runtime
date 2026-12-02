import { describe, expect, it } from 'vitest';
import { Color, MeshPhysicalMaterial } from 'three';
import { AGENT_LOOK, AGENT_LOOK_IDS, OPTIC_FLAG } from '../shared/agentLook';
import { createAgentPose } from './agentPose';
import { opticFillBoundary, opticGridCellCenter, opticPose, opticUniformValues, OPTIC_SHAPE_ID, patchAgentOpticMaterial } from './heroOptic';

const allShapes = new Set(Object.values(OPTIC_SHAPE_ID));

describe('opticPose', () => {
  it('covers the ten identity shapes and preserves their authored shader parameters', () => {
    const shapeIds = new Set<number>();
    for (const id of AGENT_LOOK_IDS) {
      const { optic } = AGENT_LOOK[id];
      const data = opticUniformValues(optic);
      shapeIds.add(data.shape);
      expect(data.eye).toEqual([optic.w, optic.h, optic.x, optic.slant]);
      expect(data.flags[0]).toBe(optic.flags);
      expect(data.style.every(Number.isFinite)).toBe(true);
      expect([...data.extraA, ...data.extraB, ...data.extraC, ...data.extraD].every(Number.isFinite)).toBe(true);
    }
    expect(shapeIds).toEqual(allShapes);
    expect(opticUniformValues(AGENT_LOOK.financier.optic).extraA).toEqual([0.045, 0.15, 0.003, 0]);
    expect(opticUniformValues(AGENT_LOOK.librarian.optic).extraB.slice(0, 2)).toEqual([-0.03, 0.006]);
    expect(opticUniformValues(AGENT_LOOK.forecaster.optic).extraC[0]).toBe(0.3);
    expect(opticUniformValues(AGENT_LOOK.polybot.optic).flags[0] & OPTIC_FLAG.blinkSweep).toBeTruthy();
    expect(opticUniformValues(AGENT_LOOK.reader.optic).flags[1]).toBe(1.45); // retained in look data, not applied until working-state design lands
    expect(opticUniformValues(AGENT_LOOK.strix.optic).flags[2]).toBe(0.024); // working pupil is likewise deferred
    expect(opticUniformValues(AGENT_LOOK.growth_measurement.optic).extraD.slice(1, 3)).toEqual([0, 0.5]); // designed hollow left ring and half-filled right rest disc
  });

  it('maps existing glance, blink, rest lids, and the conservative closed/open speech rule', () => {
    const pose = createAgentPose();
    pose.eyesX = 0.012;
    pose.eyesY = 0.25;
    pose.mouth = { w: 0.05, h: 0.004 };
    const henry = opticPose(pose, AGENT_LOOK.henry.optic, '#f6e9c9', 0.6, undefined, true);
    expect(henry.eyeX).toBe(0.012);
    expect(henry.eyeY).toBe(0.25);
    expect(henry.lids).toEqual([0.18, 0.18]);
    expect(henry.voice.visible).toBe(false);
    pose.mouth.h = 0.008;
    expect(opticPose(pose, AGENT_LOOK.henry.optic, '#f6e9c9', 0.6, undefined, true).voice.visible).toBe(false);
    pose.mouth.h = 0.012;
    expect(opticPose(pose, AGENT_LOOK.henry.optic, '#f6e9c9', 0.6, undefined, true).voice.visible).toBe(true);
    expect(opticPose(pose, AGENT_LOOK.reader.optic, '#a6f0d6', 0.6, undefined, false).voice.visible).toBe(false);
    expect(opticPose(pose, AGENT_LOOK.picker.optic, '#d6edb2', 0.6).lids).toEqual([0, 0.4]);
  });

  it('keeps existing state intensity semantics and only applies the authored dim-blink multiplier', () => {
    const pose = createAgentPose();
    pose.eyesY = 0.5;
    expect(opticPose(pose, AGENT_LOOK.henry.optic, '#f6e9c9', 0.6).intensity).toBe(0.6);
    expect(opticPose(pose, AGENT_LOOK.watcher.optic, '#c6dbfa', 0.6).intensity).toBeCloseTo(0.39);
    pose.eyesY = Number.NaN;
    expect(opticPose(pose, AGENT_LOOK.watcher.optic, '#c6dbfa', 0.6).intensity).toBeCloseTo(0.6);
  });

  it('pins bottom-up fill endpoints and the designed 2 × 4 grid coordinates', () => {
    expect([0, 0.5, 1].map(fill => opticFillBoundary(0.04, fill))).toEqual([-0.04, 0, 0.04]);
    const cells = [opticGridCellCenter(0, 0, 0.034, 0.012), opticGridCellCenter(3, 1, 0.034, 0.012)];
    expect(cells).toEqual([[-0.069, 0.023], [0.069, -0.023]]);
    expect(cells[1][0] + 0.017).toBeCloseTo(0.086, 12);
    expect(cells[0][1] + 0.017).toBeCloseTo(0.04, 12);
  });
});

describe('patchAgentOpticMaterial', () => {
  it('injects local-position SDF code with a stable key and updates uniforms without rebuilding', () => {
    const material = new MeshPhysicalMaterial();
    const initial = opticPose(createAgentPose(), AGENT_LOOK.henry.optic, '#f6e9c9', 0.6);
    const binding = patchAgentOpticMaterial(material, AGENT_LOOK.henry.optic, initial, true);
    const shader = {
      uniforms: {},
      vertexShader: '#include <common>\nvoid main() {\n#include <begin_vertex>\n}',
      fragmentShader: '#include <common>\nvoid main() { vec3 totalEmissiveRadiance = emissive; }',
    };
    material.onBeforeCompile!(shader as never, {} as never);
    expect(material.customProgramCacheKey()).toBe('agent-optic-v1');
    expect(shader.vertexShader).toContain('vAgentFaceXY = position.xy');
    expect(shader.fragmentShader).toContain('agentOpticCoverage(vAgentFaceXY)');
    expect(shader.fragmentShader).toContain('agentSdRoundBox');
    expect(shader.fragmentShader).toContain('row < 2');
    expect(shader.fragmentShader).toContain('col < 4');
    expect(shader.fragmentShader).toContain('if (lid > 0.0 && p.y > lidEdge) return 0.0');
    expect(shader.fragmentShader).toContain('bottomFillBoundary = -r + 2.0 * r * level');
    expect(shader.fragmentShader).toContain('if (rightEye > 0.5) {');

    const voiceVector = (shader.uniforms as Record<string, { value: unknown }>).uAgentOpticVoice.value;
    binding.updateState('#ffb347', 0.8);
    const pose = createAgentPose();
    pose.eyesX = -0.01; pose.eyesY = 0.4; pose.mouth = { w: 0.054, h: 0.04 };
    binding.updatePose(pose);
    const uniforms = shader.uniforms as Record<string, { value: unknown }>;
    expect(uniforms.uAgentOpticPoseEyeX.value).toBe(-0.01);
    expect(uniforms.uAgentOpticPoseEyeY.value).toBe(0.4);
    expect(uniforms.uAgentOpticLidLeft.value).toBe(0.18);
    expect(uniforms.uAgentOpticLidRight.value).toBe(0.18);
    expect(uniforms.uAgentOpticVoiceVisible.value).toBe(1);
    expect(uniforms.uAgentOpticVoice.value).toBe(voiceVector);
    expect((uniforms.uAgentOpticVoice.value as number[]).slice(2)).toEqual([0.054, 0.04]);
    expect((uniforms.uAgentOpticHue.value as Color).getHexString()).toBe('ffb347');
    expect(uniforms.uAgentOpticIntensity.value).toBe(0.8);
    expect(uniforms.uAgentOpticExtraD.value).toEqual([0.06, 0, 0.5, 0.18]);
    expect(material.userData.agentOptic).toEqual({ version: 'agent-optic-v1', voiceVisible: true });
    material.dispose();
  });
});
