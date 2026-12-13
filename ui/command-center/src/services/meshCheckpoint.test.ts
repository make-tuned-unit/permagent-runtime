import { describe, expect, it, vi } from 'vitest';
import { createViemMeshCheckpointReader, parseMeshPolicyWitness, validateMeshCheckpointPins, verifyMeshPolicyCheckpoint, meshPolicyLeaf, meshPolicyManifest, meshPolicyRoot,
  type MeshCheckpointReadClient, type MeshCheckpointPins, type MeshPolicyWitness } from './meshCheckpoint';
import type { VerifiedGroupRecord } from './verifiedAgentEnrollment';

const fixtureAddress = (n: number) => `0x${n.toString(16).padStart(40, '0')}` as `0x${string}`;
const record = {
  groupId: 'group-local-proof',
  membershipEpoch: 7,
  members: [{
    agentId: 'agent-a', deviceKeyId: 'device-a', ownerKeyId: 'owner-a', issuerKeyId: 'issuer-a',
    scopes: ['presence', 'compute'], expiresAt: 9000, revoked: false,
    invitation: { issuerKeyId: 'issuer-a', expiresAt: 9000 },
  }],
} as unknown as VerifiedGroupRecord;
const pins: MeshCheckpointPins = {
  chainId: 31337,
  rpcUrl: 'http://127.0.0.1:8545',
  contractAddress: fixtureAddress(1),
  publisherAddress: fixtureAddress(2),
};
const witness: MeshPolicyWitness = {
  protocol: 'permagent-mesh-policy-witness-v1',
  groupId: record.groupId,
  membershipEpoch: record.membershipEpoch,
  revision: 3,
  salt: `0x${'11'.repeat(32)}`,
  siblings: [{ side: 'right', hash: `0x${'22'.repeat(32)}` }],
};
const root = meshPolicyRoot(meshPolicyLeaf(pins, witness, meshPolicyManifest(record)), witness.siblings);
const baseReader = (overrides: Partial<MeshCheckpointReadClient> = {}): MeshCheckpointReadClient => ({
  getChainId: async () => pins.chainId,
  getFinalizedBlock: async () => ({ number: 12n, hash: `0x${'ab'.repeat(32)}` }),
  getBlockAt: async () => ({ hash: `0x${'ab'.repeat(32)}` }),
  getCode: async () => '0x6000',
  readLatest: async () => [3n, root] as const,
  ...overrides,
});

describe('private Mesh EVM policy checkpoint reader', () => {
  it('matches a salted witness for the current roster and epoch at the finalized block', async () => {
    const result = await verifyMeshPolicyCheckpoint({
      record, pins, witnessSource: JSON.stringify(witness), reader: baseReader(),
    });
    expect(result).toMatchObject({ ok: true, chainId: 31337, revision: 3, finalizedBlockNumber: '12' });
  });

  it('rejects stale local roster, stale revision, wrong publisher/root, missing contract, chain mismatch and reorg', async () => {
    await expect(verifyMeshPolicyCheckpoint({ record: { ...record, membershipEpoch: 8 }, pins,
      witnessSource: JSON.stringify(witness), reader: baseReader() })).rejects.toThrow(/stale for the current local roster/);
    await expect(verifyMeshPolicyCheckpoint({ record, pins, witnessSource: JSON.stringify(witness),
      reader: baseReader({ readLatest: async () => [4n, root] }) })).rejects.toThrow(/revision 3 is stale/);
    await expect(verifyMeshPolicyCheckpoint({ record, pins, witnessSource: JSON.stringify(witness),
      reader: baseReader({ readLatest: async () => [3n, `0x${'33'.repeat(32)}`] }) })).rejects.toThrow(/does not match/);
    await expect(verifyMeshPolicyCheckpoint({ record, pins, witnessSource: JSON.stringify(witness),
      reader: baseReader({ getCode: async () => '0x' }) })).rejects.toThrow(/no code/);
    await expect(verifyMeshPolicyCheckpoint({ record, pins, witnessSource: JSON.stringify(witness),
      reader: baseReader({ getChainId: async () => 1 }) })).rejects.toThrow(/chain ID mismatch/);
    await expect(verifyMeshPolicyCheckpoint({ record, pins, witnessSource: JSON.stringify(witness),
      reader: baseReader({ getBlockAt: async () => ({ hash: `0x${'cd'.repeat(32)}` }) }) })).rejects.toThrow(/reorganization/);
    let finalizedReads = 0;
    await expect(verifyMeshPolicyCheckpoint({ record, pins, witnessSource: JSON.stringify(witness),
      reader: baseReader({ getFinalizedBlock: async () => (++finalizedReads === 1
        ? { number: 12n, hash: `0x${'ab'.repeat(32)}` }
        : { number: 11n, hash: `0x${'9a'.repeat(32)}` }) }) })).rejects.toThrow(/height moved backwards/);
  });

  it('keeps the RPC request on the pinned endpoint without ambient credentials', async () => {
    const fetch = vi.spyOn(globalThis, 'fetch').mockResolvedValue(
      new Response(JSON.stringify({ jsonrpc: '2.0', id: 1, result: '0x7a69' })),
    );
    try {
      expect(await createViemMeshCheckpointReader(pins).getChainId()).toBe(31337);
      expect(fetch).toHaveBeenCalledWith(new URL(pins.rpcUrl).href, expect.objectContaining({
        redirect: 'error', credentials: 'omit', referrerPolicy: 'no-referrer',
      }));
    } finally {
      fetch.mockRestore();
    }
  });

  it('does not accept RPC or pin values from witness JSON and only allows loopback HTTP', () => {
    expect(() => parseMeshPolicyWitness(JSON.stringify({ ...witness, rpcUrl: 'http://evil.example' }))).toThrow(/pins must be entered separately/);
    expect(() => validateMeshCheckpointPins({ ...pins, rpcUrl: 'https://public.example/rpc' })).toThrow(/loopback RPC/);
    expect(() => validateMeshCheckpointPins({ ...pins, rpcUrl: 'http://127.0.0.1:8545', contractAddress: 'not-an-address' })).toThrow(/valid EVM address/);
  });
});
