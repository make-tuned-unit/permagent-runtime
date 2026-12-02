import {
  createPublicClient,
  defineChain,
  encodeAbiParameters,
  getAddress,
  isAddress,
  isHex,
  keccak256,
  http,
  type Address,
  type Hex,
} from 'viem';
import type { VerifiedGroupRecord } from './verifiedAgentEnrollment';

export const MESH_POLICY_WITNESS_PROTOCOL = 'permagent-mesh-policy-witness-v1';
const MAX_WITNESS_CHARS = 24_000;
const ZERO_HASH = `0x${'0'.repeat(64)}` as Hex;

const checkpointAbi = [{
  type: 'function', name: 'latest', stateMutability: 'view',
  inputs: [{ name: 'issuer', type: 'address' }],
  outputs: [{ name: 'revision', type: 'uint64' }, { name: 'root', type: 'bytes32' }],
}] as const;

export interface MeshCheckpointPins {
  chainId: number;
  rpcUrl: string;
  contractAddress: Address;
  publisherAddress: Address;
}

export interface MeshPolicyWitness {
  protocol: typeof MESH_POLICY_WITNESS_PROTOCOL;
  groupId: string;
  membershipEpoch: number;
  revision: number;
  salt: Hex;
  siblings: Array<{ side: 'left' | 'right'; hash: Hex }>;
}

export interface MeshCheckpointReadClient {
  getChainId(): Promise<number>;
  getFinalizedBlock(): Promise<{ number: bigint; hash: Hex }>;
  getBlockAt(number: bigint): Promise<{ hash: Hex }>;
  getCode(address: Address, blockNumber: bigint): Promise<Hex | undefined>;
  readLatest(publisher: Address, contract: Address, blockNumber: bigint): Promise<readonly [bigint, Hex]>;
}

export interface MeshCheckpointVerification {
  ok: true;
  chainId: number;
  contractAddress: Address;
  publisherAddress: Address;
  revision: number;
  finalizedBlockNumber: string;
  finalizedBlockHash: Hex;
}

function assertLocalRpcUrl(raw: string): URL {
  let url: URL;
  try { url = new URL(raw); } catch { throw new Error('Enter a valid local RPC URL.'); }
  const host = url.hostname.toLowerCase().replace(/^\[|\]$/g, '');
  if (url.protocol !== 'http:' || !['127.0.0.1', 'localhost', '::1'].includes(host)
    || url.username || url.password) {
    throw new Error('This verification path only accepts an unauthenticated HTTP loopback RPC endpoint.');
  }
  return url;
}

function asAddress(value: string, label: string): Address {
  if (!isAddress(value)) throw new Error(`${label} must be a valid EVM address.`);
  const address = getAddress(value);
  if (BigInt(address) === 0n) throw new Error(`${label} cannot be the zero address.`);
  return address;
}

export function validateMeshCheckpointPins(input: {
  chainId: number | string;
  rpcUrl: string;
  contractAddress: string;
  publisherAddress: string;
}): MeshCheckpointPins {
  const chainId = typeof input.chainId === 'number' ? input.chainId : Number(input.chainId.trim());
  if (!Number.isSafeInteger(chainId) || chainId <= 0) throw new Error('Chain ID must be a positive safe integer.');
  assertLocalRpcUrl(input.rpcUrl.trim());
  return {
    chainId,
    rpcUrl: input.rpcUrl.trim(),
    contractAddress: asAddress(input.contractAddress.trim(), 'Contract pin'),
    publisherAddress: asAddress(input.publisherAddress.trim(), 'Publisher pin'),
  };
}

function onlyKeys(value: Record<string, unknown>, allowed: readonly string[], label: string): void {
  for (const key of Object.keys(value)) {
    if (!allowed.includes(key)) throw new Error(`${label} contains unsupported field “${key}”; trust pins must be entered separately.`);
  }
}

export function parseMeshPolicyWitness(source: string): MeshPolicyWitness {
  if (typeof source !== 'string' || source.length === 0 || source.length > MAX_WITNESS_CHARS) {
    throw new Error('Witness JSON is empty or exceeds the 24 KB limit.');
  }
  let parsed: unknown;
  try { parsed = JSON.parse(source); } catch { throw new Error('Witness is not valid JSON.'); }
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) throw new Error('Witness must be a JSON object.');
  const raw = parsed as Record<string, unknown>;
  onlyKeys(raw, ['protocol', 'groupId', 'membershipEpoch', 'revision', 'salt', 'siblings'], 'Witness');
  if (raw.protocol !== MESH_POLICY_WITNESS_PROTOCOL) throw new Error('Unsupported policy witness protocol.');
  if (typeof raw.groupId !== 'string' || raw.groupId.length < 1 || raw.groupId.length > 160) throw new Error('Witness group ID is invalid.');
  for (const key of ['membershipEpoch', 'revision'] as const) {
    if (!Number.isSafeInteger(raw[key]) || (raw[key] as number) < 1) throw new Error(`Witness ${key} is invalid.`);
  }
  if (typeof raw.salt !== 'string' || !isHex(raw.salt, { strict: true }) || raw.salt.length !== 66) {
    throw new Error('Witness salt must be exactly 32 bytes of hex.');
  }
  if (!Array.isArray(raw.siblings) || raw.siblings.length > 32) throw new Error('Witness proof path is invalid or too long.');
  const siblings = raw.siblings.map((entry, index) => {
    if (!entry || typeof entry !== 'object' || Array.isArray(entry)) throw new Error(`Witness sibling ${index + 1} is invalid.`);
    const item = entry as Record<string, unknown>;
    onlyKeys(item, ['side', 'hash'], `Witness sibling ${index + 1}`);
    if ((item.side !== 'left' && item.side !== 'right') || typeof item.hash !== 'string'
      || !isHex(item.hash, { strict: true }) || item.hash.length !== 66) {
      throw new Error(`Witness sibling ${index + 1} must contain a side and a 32-byte hash.`);
    }
    return { side: item.side as 'left' | 'right', hash: item.hash as Hex };
  });
  return {
    protocol: MESH_POLICY_WITNESS_PROTOCOL,
    groupId: raw.groupId,
    membershipEpoch: raw.membershipEpoch as number,
    revision: raw.revision as number,
    salt: raw.salt as Hex,
    siblings,
  };
}

/** A canonical private preimage. It is hashed locally and is never sent to the RPC. */
export function meshPolicyManifest(record: VerifiedGroupRecord): string {
  const members = record.members.map(member => ({
    agentId: member.agentId,
    deviceKeyId: member.deviceKeyId,
    ownerKeyId: member.ownerKeyId,
    issuerKeyId: member.invitation.issuerKeyId,
    scopes: [...member.scopes].sort(),
    expiresAt: member.invitation.expiresAt,
    revoked: member.revoked,
  })).sort((a, b) => a.deviceKeyId.localeCompare(b.deviceKeyId));
  return JSON.stringify({
    protocol: 'permagent-private-group-policy-v1',
    groupId: record.groupId,
    membershipEpoch: record.membershipEpoch,
    members,
  });
}

export function meshPolicyLeaf(pins: Pick<MeshCheckpointPins, 'chainId' | 'contractAddress' | 'publisherAddress'>,
  witness: Pick<MeshPolicyWitness, 'revision' | 'salt'>, manifest: string): Hex {
  return keccak256(encodeAbiParameters(
    [{ type: 'uint256' }, { type: 'address' }, { type: 'address' }, { type: 'uint64' }, { type: 'bytes32' }, { type: 'string' }],
    [BigInt(pins.chainId), pins.contractAddress, pins.publisherAddress, BigInt(witness.revision), witness.salt, manifest],
  ));
}

export function meshPolicyRoot(leaf: Hex, siblings: MeshPolicyWitness['siblings']): Hex {
  return siblings.reduce((current, sibling) => keccak256(encodeAbiParameters(
    [{ type: 'bytes32' }, { type: 'bytes32' }],
    sibling.side === 'left' ? [sibling.hash, current] : [current, sibling.hash],
  )), leaf);
}

export function createViemMeshCheckpointReader(pins: MeshCheckpointPins): MeshCheckpointReadClient {
  const chain = defineChain({
    id: pins.chainId,
    name: `Locally pinned EVM ${pins.chainId}`,
    nativeCurrency: { name: 'Local test unit', symbol: 'loc', decimals: 18 },
    rpcUrls: { default: { http: [pins.rpcUrl] } },
  });
  const client = createPublicClient({
    chain,
    transport: http(pins.rpcUrl, {
      retryCount: 0,
      timeout: 3000,
      fetchOptions: { redirect: 'error', credentials: 'omit', referrerPolicy: 'no-referrer' },
    }),
  });
  return {
    getChainId: () => client.getChainId(),
    getFinalizedBlock: async () => {
      const block = await client.getBlock({ blockTag: 'finalized' });
      if (block.number === null || !block.hash) throw new Error('RPC returned no finalized block number or hash.');
      return { number: block.number, hash: block.hash };
    },
    getBlockAt: async number => {
      const block = await client.getBlock({ blockNumber: number });
      if (!block.hash) throw new Error('RPC returned no hash for the pinned finalized block.');
      return { hash: block.hash };
    },
    getCode: (address, blockNumber) => client.getCode({ address, blockNumber }),
    readLatest: (publisher, contract, blockNumber) => client.readContract({
      address: contract, abi: checkpointAbi, functionName: 'latest', args: [publisher], blockNumber,
    }),
  };
}

export async function verifyMeshPolicyCheckpoint(input: {
  record: VerifiedGroupRecord;
  pins: MeshCheckpointPins;
  witnessSource: string;
  reader?: MeshCheckpointReadClient;
}): Promise<MeshCheckpointVerification> {
  const pins = validateMeshCheckpointPins(input.pins);
  const witness = parseMeshPolicyWitness(input.witnessSource);
  if (witness.groupId !== input.record.groupId) throw new Error('Witness belongs to a different local group.');
  if (witness.membershipEpoch !== input.record.membershipEpoch) throw new Error('Witness is stale for the current local roster epoch.');
  const reader = input.reader ?? createViemMeshCheckpointReader(pins);
  const chainId = await reader.getChainId();
  if (chainId !== pins.chainId) throw new Error(`RPC chain ID mismatch: pinned ${pins.chainId}, observed ${chainId}.`);
  const finalized = await reader.getFinalizedBlock();
  if (finalized.number < 1n || finalized.hash === ZERO_HASH) throw new Error('RPC has no finalized checkpoint block.');
  const code = await reader.getCode(pins.contractAddress, finalized.number);
  if (!code || code === '0x') throw new Error('Pinned checkpoint contract has no code at the finalized block.');
  const [revision, root] = await reader.readLatest(pins.publisherAddress, pins.contractAddress, finalized.number);
  if (revision !== BigInt(witness.revision)) throw new Error(`Witness revision ${witness.revision} is stale; pinned publisher checkpoint is at revision ${revision}.`);
  if (!root || root === ZERO_HASH) throw new Error('Pinned publisher has no checkpoint at the finalized block.');
  const expected = meshPolicyRoot(meshPolicyLeaf(pins, witness, meshPolicyManifest(input.record)), witness.siblings);
  if (expected.toLowerCase() !== root.toLowerCase()) throw new Error('Private witness does not match the pinned publisher root for this roster.');
  const finalizedAgain = await reader.getFinalizedBlock();
  if (finalizedAgain.number < finalized.number) throw new Error('Finalized height moved backwards during verification; possible reorganization.');
  const finalHash = await reader.getBlockAt(finalized.number);
  if (finalHash.hash.toLowerCase() !== finalized.hash.toLowerCase()) throw new Error('Finalized block hash changed during verification; possible reorganization.');
  return {
    ok: true,
    chainId,
    contractAddress: pins.contractAddress,
    publisherAddress: pins.publisherAddress,
    revision: Number(revision),
    finalizedBlockNumber: finalized.number.toString(),
    finalizedBlockHash: finalized.hash,
  };
}
