import { describe, expect, it } from 'vitest';
import { decodeActivation, encodeActivation } from './meshActivationCodec';
import { MESH_SPLIT_MODEL, MESH_SPLIT_LIMITS, isPinnedMeshSplitExecutor, type MeshSplitExecutorDescription } from './meshSplitExecutor';

describe('Mesh runner admission', () => {
  it('refuses missing pins and unknown roles even when asked to validate the advertised role', () => {
    const pin = { model: MESH_SPLIT_MODEL, capacity: MESH_SPLIT_LIMITS, role: 'rank0' };
    for (const missing of [{ role: null }, { role: undefined }, { role: 'rank2' }, { model: null },
      { capacity: undefined }, { capacity: { ...MESH_SPLIT_LIMITS, maxOutputTokens: 1e21 } },
      { model: { ...MESH_SPLIT_MODEL, hiddenSize: 2048 } }, { model: { ...MESH_SPLIT_MODEL, unknown: true } },
      { model: { ...MESH_SPLIT_MODEL, manifestSha256: 'unverified' } }]) {
      const description = { ...pin, ...missing } as unknown as MeshSplitExecutorDescription;
      expect(isPinnedMeshSplitExecutor(description, description.role)).toBe(false);
    }
  });
});

describe('Bounded BF16 activation codec', () => {
  it.each([1, 2, 8])('round trips %i positions byte-for-byte with standard base64', positions => {
    const bytes = Uint8Array.from({ length: positions * 1152 }, (_, i) => (i * 71) & 255);
    const wire = encodeActivation(bytes);
    expect(wire).toBe(btoa(String.fromCharCode(...bytes)));
    expect(decodeActivation(wire)).toEqual(bytes);
  });

  it('enforces frame bounds before conversion and rejects whitespace, URL alphabet and padding', () => {
    for (const bad of ['', 'A'.repeat(1535), 'A'.repeat(1536 * 9), ...['=', '_', '-', ' ', '\n'].map(c => 'A'.repeat(1535) + c)]) {
      expect(() => decodeActivation(bad)).toThrow(/malformed/);
    }
    for (const size of [0, 1151, 1152 * 9]) expect(() => encodeActivation(new Uint8Array(size))).toThrow(/size/);
  });
});
