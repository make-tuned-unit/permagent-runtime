/**
 * Local-only integration proof: real verifier membership and compute scope
 * gate one fixed synthetic MLX fixture process. This is not product dispatch.
 * Run only on the research Mac with RUN_MLX_LOCAL_FIXTURE=1.
 */
import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, resolve, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import {
  createMembershipArtifacts,
  deviceChallengePayload,
  deviceComputeConsentPayload,
  exportPublicJwk,
  fingerprintPublicJwk,
  generateDeviceKeyPair,
  signGroupPayload,
  VerifiedAgentGroupService,
  type AgentGroupClaims,
  type PinnedGroup,
  type VerifiedAgentPresence,
} from './verifiedAgentGroup';

const enabled = process.env.RUN_MLX_LOCAL_FIXTURE === '1';
const localOnly = enabled ? describe : describe.skip;
const AUDIENCE = 'permagent-local-split-fixture-v1';
const GROUP_ID = 'research-fixture-group';
const ROOM_ID = 'research-fixture-room';
const FIXTURE_ID = 'synthetic-split-transformer-v1';
const LEASE_TTL_MS = 30_000;
const MAX_CHILD_OUTPUT_BYTES = 256 * 1024;
const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), '../../../../');
const fixtureCommand = resolve(repoRoot, 'docs/research/mesh-split-bench/run_local_fixture.sh');
const evidencePath = resolve(repoRoot, 'docs/research/mesh-split-bench/evidence/verified-group-local.json');

interface Peer {
  presence: VerifiedAgentPresence;
  deviceId: string;
  context: {
    audience: string; groupId: string; roomId: string; sessionId: string;
    localDtlsFingerprint: string; remoteDtlsFingerprint: string;
  };
}

interface FixtureLease {
  leaseId: string;
  fixtureId: typeof FIXTURE_ID;
  groupId: string;
  membershipEpoch: number;
  participantDeviceIds: readonly string[];
  issuedAt: number;
  expiresAt: number;
  dataScope: 'synthetic-only';
  input: Readonly<{ promptLen: 8; decodeTokens: 8; repeats: 5; batches: readonly [1, 4] }>;
}

type LeaseState = 'issued' | 'running' | 'consumed';

/** Ephemeral lease rules used only by this local integration harness. */
class LocalFixtureLeaseBook {
  private readonly leases = new Map<string, { lease: FixtureLease; peers: readonly Peer[]; state: LeaseState }>();

  constructor(private readonly verifier: VerifiedAgentGroupService) {}

  issue(peers: readonly Peer[], now: number): FixtureLease | null {
    if (!Number.isFinite(now) || now <= 0) return null;
    if (!this.authorizedPeers(peers, now)) return null;
    const group = peers[0].presence.groupId;
    const expiresAt = Math.min(now + LEASE_TTL_MS, ...peers.map((peer) => peer.presence.expiresAt));
    if (expiresAt <= now) return null;
    const lease: FixtureLease = Object.freeze({
      leaseId: crypto.randomUUID(), fixtureId: FIXTURE_ID, groupId: group,
      membershipEpoch: peers[0].presence.membershipEpoch,
      participantDeviceIds: Object.freeze(peers.map((peer) => peer.deviceId).sort()),
      issuedAt: now, expiresAt,
      dataScope: 'synthetic-only',
      input: Object.freeze({ promptLen: 8, decodeTokens: 8, repeats: 5, batches: Object.freeze([1, 4]) as readonly [1, 4] }),
    });
    this.leases.set(lease.leaseId, { lease, peers, state: 'issued' });
    return lease;
  }

  begin(lease: FixtureLease, now: number): boolean {
    const entry = this.leases.get(lease.leaseId);
    if (!entry || entry.lease !== lease || entry.state !== 'issued' || !this.leaseCurrent(entry, now)) return false;
    entry.state = 'running';
    return true;
  }

  collect(lease: FixtureLease, _receipt: unknown, now: number): boolean {
    const entry = this.leases.get(lease.leaseId);
    if (!entry || entry.lease !== lease || entry.state !== 'running') return false;
    entry.state = 'consumed';
    return this.leaseCurrent(entry, now);
  }

  private leaseCurrent(entry: { lease: FixtureLease; peers: readonly Peer[]; state: LeaseState }, now: number): boolean {
    const { lease, peers } = entry;
    return Number.isFinite(now) && now < lease.expiresAt
      && peers.length === 2
      && peers[0].presence.groupId === lease.groupId
      && peers[1].presence.groupId === lease.groupId
      && peers.every((peer) => peer.presence.membershipEpoch === lease.membershipEpoch
        && this.verifier.isComputeAuthorized(peer.presence, { ...peer.context, now }))
      && new Set(peers.map((peer) => peer.deviceId)).size === 2;
  }

  private authorizedPeers(peers: readonly Peer[], now: number): boolean {
    return peers.length === 2
      && peers[0].presence.groupId === peers[1].presence.groupId
      && peers[0].presence.membershipEpoch === peers[1].presence.membershipEpoch
      && new Set(peers.map((peer) => peer.deviceId)).size === 2
      && peers.every((peer) => this.verifier.isComputeAuthorized(peer.presence, { ...peer.context, now }));
  }
}

async function createVerifiedPeers(
  now: number,
  scopes: readonly ('presence' | 'compute')[] = ['presence', 'compute'],
  localOptIn: readonly [boolean, boolean] = [true, true],
) {
  const issuer = await crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, true, ['sign', 'verify']);
  const owners = await Promise.all([0, 1].map(() => crypto.subtle.generateKey(
    { name: 'ECDSA', namedCurve: 'P-256' }, true, ['sign', 'verify'],
  )));
  const devices = await Promise.all([0, 1].map(() => generateDeviceKeyPair()));
  const issuerId = await fingerprintPublicJwk(await exportPublicJwk(issuer.publicKey));
  const ownerIds = await Promise.all(owners.map(async (pair) => fingerprintPublicJwk(await exportPublicJwk(pair.publicKey))));
  const deviceIds = await Promise.all(devices.map(async (pair) => fingerprintPublicJwk(await exportPublicJwk(pair.publicKey))));
  const group: PinnedGroup = {
    groupId: GROUP_ID, membershipEpoch: 9,
    members: devices.map((_pair, i) => ({
      agentId: `synthetic-agent-${i}`, ownerKeyId: ownerIds[i], deviceKeyId: deviceIds[i],
      scopes: [...scopes], revoked: false,
    })),
  };
  const verifier = new VerifiedAgentGroupService(
    new Map([[issuerId, issuer.publicKey]]),
    new Map(owners.map((pair, i) => [ownerIds[i], pair.publicKey])),
    new Map(devices.map((pair, i) => [deviceIds[i], pair.publicKey])),
    new Map([[group.groupId, group]]),
  );
  const peers: Peer[] = [];
  for (let i = 0; i < devices.length; i++) {
    const claims: AgentGroupClaims = {
      agentId: `synthetic-agent-${i}`, ownerKeyId: ownerIds[i], issuerKeyId: issuerId,
      deviceKeyId: deviceIds[i], groupId: GROUP_ID, membershipEpoch: group.membershipEpoch,
      expiresAt: now + 300_000, scopes: [...scopes],
    };
    const artifacts = await createMembershipArtifacts({
      claims, ownerPrivateKey: owners[i].privateKey, issuerPrivateKey: issuer.privateKey,
    });
    const context = {
      audience: AUDIENCE, groupId: GROUP_ID, roomId: ROOM_ID, sessionId: `fixture-session-${i}`,
      localDtlsFingerprint: `sha-256 fixture-local-${i}`,
      remoteDtlsFingerprint: `sha-256 fixture-remote-${i}`,
    };
    const challenge = verifier.createChallenge({ ...context, deviceKeyId: deviceIds[i], now });
    const signature = await signGroupPayload(devices[i].privateKey, deviceChallengePayload(claims, challenge));
    const computeConsent = scopes.includes('compute') && localOptIn[i] ? {
      challengeId: challenge.challengeId,
      membershipEpoch: claims.membershipEpoch,
      expiresAt: now + 120_000,
      signature: await signGroupPayload(devices[i].privateKey,
        deviceComputeConsentPayload(claims, challenge, now + 120_000)),
    } : undefined;
    const result = await verifier.verifyPeer({
      challengeId: challenge.challengeId, expectedAudience: AUDIENCE, expectedRoomId: ROOM_ID,
      expectedGroupId: GROUP_ID, expectedSessionId: context.sessionId,
      expectedLocalDtlsFingerprint: context.localDtlsFingerprint,
      expectedRemoteDtlsFingerprint: context.remoteDtlsFingerprint,
      invitation: artifacts.invitation, grant: artifacts.grant,
      deviceProof: { challengeId: challenge.challengeId, challenge, signature,
        ...(computeConsent ? { computeConsent } : {}) }, now: now + 1,
    });
    if (!result.ok) throw new Error(`synthetic proof rejected: ${result.reason}`);
    peers.push({ presence: result.presence, deviceId: deviceIds[i], context });
  }
  return { verifier, group, peers };
}

function validateSingleFixtureReceipt(stdout: string) {
  const lines = stdout.trim().split('\n');
  if (lines.length !== 2) throw new Error(`expected exactly two rank receipts, found ${lines.length}`);
  const records = lines.map((line) => JSON.parse(line) as Record<string, unknown>);
  if (records.filter((row) => row.kind === 'split_benchmark').length !== 1
    || records.filter((row) => row.kind === 'worker_memory').length !== 1) {
    throw new Error('expected one rank-0 benchmark and one rank-1 memory receipt');
  }
  const benchmark = records.find((row) => row.kind === 'split_benchmark')!;
  const worker = records.find((row) => row.kind === 'worker_memory')!;
  if (benchmark.fixture_id !== FIXTURE_ID || benchmark.world_size !== 2
    || JSON.stringify(benchmark.executed_ranks) !== '[0,1]'
    || benchmark.network_scope !== 'MLX ring over 127.0.0.1 loopback only'
    || benchmark.input_class !== 'synthetic-fixed-token-pattern'
    || benchmark.prompt_len !== 8 || benchmark.decode_tokens !== 8 || benchmark.repeats !== 5
    || benchmark.verified_serial_greedy_parity !== true
    || typeof benchmark.max_abs_logit_error !== 'number'
    || typeof benchmark.parity_tolerance !== 'number'
    || benchmark.max_abs_logit_error > benchmark.parity_tolerance
    || worker.rank !== 1 || JSON.stringify(worker.partition_layers) !== '[1]') {
    throw new Error('bounded fixture receipt failed workload or parity validation');
  }
  const partitioning = benchmark.partitioning as Record<string, unknown>;
  if (JSON.stringify(partitioning.rank0_layers_during_split) !== '[0]'
    || JSON.stringify(partitioning.rank1_layers_during_split) !== '[1]'
    || partitioning.serial_reference_storage_measured_separately !== true
    || typeof partitioning.split_block_parameter_bytes_per_rank !== 'number'
    || partitioning.split_block_parameter_bytes_per_rank <= 0) {
    throw new Error('split rank storage or reference allocation was not evidenced');
  }
  const modes = benchmark.modes as Record<string, Record<string, Record<string, unknown>>>;
  // Eight prompt tokens, eight generated tokens, 64 activation channels.
  const bytesPerBatchItem: Record<string, number> = {
    full_prefix_logits: 25_600, stage_kv_logits: 5_888,
    stage_kv_token_ids: 3_872, stage_kv_token_ids_fp16_wire: 1_952,
  };
  const expectedModes = Object.keys(bytesPerBatchItem);
  if (JSON.stringify(Object.keys(modes).sort()) !== JSON.stringify(expectedModes.sort())) {
    throw new Error('receipt mode set differs from the fixed fixture modes');
  }
  const errors = benchmark.max_abs_logit_error_by_mode as Record<string, number>;
  for (const mode of expectedModes) {
    const tolerance = mode === 'stage_kv_token_ids_fp16_wire' ? 0.01 : 1e-5;
    if (!Number.isFinite(errors?.[mode]) || errors[mode] > tolerance) throw new Error('split logit error exceeded its budget');
    if (JSON.stringify(Object.keys(modes[mode]).sort()) !== '["1","4"]') {
      throw new Error(`unexpected batch set for ${mode}`);
    }
    for (const batch of ['1', '4']) {
      const row = modes[mode][batch];
      if (row.greedy_match_full_prefix_reference !== true || row.greedy_match_serial_kv_reference !== true
        || row.ring_activation_and_return_bytes_per_request !== bytesPerBatchItem[mode] * Number(batch)) {
        throw new Error(`parity/payload check failed for ${mode} batch=${batch}`);
      }
    }
  }
  return { benchmark, worker };
}

function runFixedFixtureOnce(home: string): Promise<{ stdout: string; stderr: string; exitCode: number }> {
  return new Promise((resolveResult, rejectResult) => {
    const safePath = '/opt/homebrew/bin:/opt/homebrew/sbin:/usr/bin:/bin:/usr/sbin:/sbin';
    const child = spawn(fixtureCommand, [], {
      cwd: repoRoot,
      shell: false,
      detached: true,
      env: { PATH: safePath, HOME: home, TMPDIR: home },
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    let stdout = '';
    let stderr = '';
    let failure: Error | null = null;
    let escalation: ReturnType<typeof setTimeout> | undefined;
    const killGroup = (signal: NodeJS.Signals) => {
      if (!child.pid) return;
      try { process.kill(-child.pid, signal); } catch { child.kill(signal); }
    };
    const stop = (reason: Error) => {
      if (failure) return;
      failure = reason;
      killGroup('SIGTERM');
      escalation = setTimeout(() => killGroup('SIGKILL'), 3_000);
    };
    const timeout = setTimeout(() => stop(new Error('fixed fixture exceeded 120 second wall timeout')), 120_000);
    child.stdout.setEncoding('utf8').on('data', (chunk: string) => {
      stdout += chunk;
      if (Buffer.byteLength(stdout) > MAX_CHILD_OUTPUT_BYTES) stop(new Error('fixed fixture stdout exceeded the local receipt limit'));
    });
    child.stderr.setEncoding('utf8').on('data', (chunk: string) => {
      stderr += chunk;
      if (Buffer.byteLength(stderr) > MAX_CHILD_OUTPUT_BYTES) stop(new Error('fixed fixture stderr exceeded the local receipt limit'));
    });
    child.on('error', (error) => {
      clearTimeout(timeout);
      if (escalation) clearTimeout(escalation);
      rejectResult(error);
    });
    child.on('close', (code) => {
      clearTimeout(timeout);
      if (escalation) clearTimeout(escalation);
      if (failure) rejectResult(failure);
      else if (code !== 0) {
        killGroup('SIGTERM');
        setTimeout(() => killGroup('SIGKILL'), 3_000).unref();
        rejectResult(new Error(`fixed fixture exited ${code}: ${stderr.slice(-4000)}`));
      }
      else resolveResult({ stdout, stderr, exitCode: code ?? 1 });
    });
  });
}

localOnly('verified group → one local synthetic split fixture (harness only)', () => {
  it('denies revoked, expired, stale-epoch, or non-compute membership before any fixture launch', async () => {
    const now = Date.now();
    const h = await createVerifiedPeers(now);
    const book = new LocalFixtureLeaseBook(h.verifier);
    expect(book.issue(h.peers, now + 300_001)).toBeNull(); // presence expired
    h.group.members[0].revoked = true;
    expect(book.issue(h.peers, now + 2)).toBeNull();
    h.group.members[0].revoked = false;
    h.group.membershipEpoch++;
    expect(book.issue(h.peers, now + 3)).toBeNull();

    const noCompute = await createVerifiedPeers(now, ['presence']);
    expect(new LocalFixtureLeaseBook(noCompute.verifier).issue(noCompute.peers, now + 2)).toBeNull();
    const noLocalConsent = await createVerifiedPeers(now, ['presence', 'compute'], [false, true]);
    expect(new LocalFixtureLeaseBook(noLocalConsent.verifier).issue(noLocalConsent.peers, now + 2)).toBeNull();
    // No child-process call exists on this path; the fixed launcher is invoked
    // only by the separate authorized case below.
  });

  it('rechecks both peers at collection and rejects an expired or revoked lease', async () => {
    const now = Date.now();
    const h = await createVerifiedPeers(now);
    const book = new LocalFixtureLeaseBook(h.verifier);
    const lease = book.issue(h.peers, now + 2);
    expect(lease).not.toBeNull();
    expect(book.begin(lease!, now + 3)).toBe(true);
    expect(book.collect(lease!, { fixtureId: FIXTURE_ID }, lease!.expiresAt)).toBe(false);

    const h2 = await createVerifiedPeers(now);
    const book2 = new LocalFixtureLeaseBook(h2.verifier);
    const lease2 = book2.issue(h2.peers, now + 2);
    expect(lease2).not.toBeNull();
    expect(book2.begin(lease2!, now + 3)).toBe(true);
    h2.group.members[1].revoked = true;
    expect(book2.collect(lease2!, { fixtureId: FIXTURE_ID }, now + 4)).toBe(false);

    const h3 = await createVerifiedPeers(now);
    const book3 = new LocalFixtureLeaseBook(h3.verifier);
    const lease3 = book3.issue(h3.peers, now + 2);
    expect(lease3).not.toBeNull();
    expect(book3.begin(lease3!, now + 3)).toBe(true);
    h3.group.membershipEpoch++;
    expect(book3.collect(lease3!, { fixtureId: FIXTURE_ID }, now + 4)).toBe(false);
  });

  it('runs exactly one bounded child process after verified admission and collects redacted evidence', async () => {
    const issuedAt = Date.now();
    const h = await createVerifiedPeers(issuedAt);
    expect(h.peers.every(peer => peer.presence.computeConsentExpiresAt !== null)).toBe(true);
    const book = new LocalFixtureLeaseBook(h.verifier);
    const lease = book.issue(h.peers, Date.now());
    expect(lease).not.toBeNull();
    expect(book.begin(lease!, Date.now())).toBe(true);

    const home = mkdtempSync(join(tmpdir(), 'mesh-fixture-home-'));
    try {
      const run = await runFixedFixtureOnce(home);
      expect(run.exitCode).toBe(0);
      const parsed = validateSingleFixtureReceipt(run.stdout);
      expect(book.collect(lease!, parsed.benchmark, Date.now())).toBe(true);
      expect(book.begin(lease!, Date.now())).toBe(false); // one-use lease cannot dispatch twice
      expect(book.collect(lease!, parsed.benchmark, Date.now())).toBe(false);

      const evidence = {
        schema: 'permagent.local-verified-synthetic-compute.v1',
        scope: 'local-only-test-harness; not product dispatch or a persistent lease service',
        authorization: {
          accepted: true,
          groupId: '[redacted]',
          membershipEpoch: lease!.membershipEpoch,
          verifiedMemberCount: 2,
          verifiedDeviceIds: '[redacted]',
          roomId: '[redacted]',
          sessionIds: '[redacted]',
          leaseId: '[redacted]',
          issuedAt: lease!.issuedAt,
          expiresAt: lease!.expiresAt,
          leaseDurationMs: lease!.expiresAt - lease!.issuedAt,
          dataScope: lease!.dataScope,
          dataScopeSource: 'local fixed-workload policy; the verifier grant only authorizes compute',
          signedGrantScopes: ['presence', 'compute'],
          signedParticipantOptInCount: h.peers.filter(peer => peer.presence.computeConsentExpiresAt !== null).length,
          participantOptInChallengeBound: true,
          participantOptInExpiresAt: Math.min(...h.peers.map(peer => peer.presence.computeConsentExpiresAt ?? 0)),
          jobDecision: 'approved before dispatch; authorization checked again at receipt collection',
        },
        launch: {
          fixedModule: 'docs/research/mesh-split-bench/run_local_fixture.sh',
          arguments: [],
          shell: false,
          wallTimeoutMs: 120_000,
          processGroupCleanup: 'SIGTERM then SIGKILL after 3 seconds on timeout/output overflow',
          invocationCount: 1,
          exitCode: run.exitCode,
          stdoutSha256: createHash('sha256').update(run.stdout).digest('hex'),
          stderrBytes: Buffer.byteLength(run.stderr),
        },
        receiptCounts: { benchmarkRecords: 1, workerMemoryRecords: 1, totalRankRecords: 2 },
        withdrawalSemantics: {
          beforeDispatch: 'revoked, stale epoch, expired, and no-compute grants denied by local tests',
          atCollection: 'lease expiry, revocation, and epoch change rejected by local tests',
          activeKernelCancellation: 'not implemented or claimed; current recheck is at collection only',
          collectedRun: 'membership remained active through receipt collection',
        },
        fixture: { ...parsed.benchmark, rank1Memory: parsed.worker },
        outcome: 'collected-after-current-membership-and-lease-revalidation',
      };
      writeFileSync(evidencePath, `${JSON.stringify(evidence, null, 2)}\n`, { mode: 0o600 });
    } finally {
      rmSync(home, { recursive: true, force: true });
    }
  }, 180_000);
});
