import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createRequire } from 'node:module';
import { once } from 'node:events';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { dirname, resolve } from 'node:path';
import { createServer } from 'node:net';
import { setTimeout as delay } from 'node:timers/promises';
import { expect, it } from 'vitest';
import { createPublicClient, createWalletClient, encodeAbiParameters, http, keccak256, zeroHash, type Hex } from 'viem';
import { foundry } from 'viem/chains';
import { meshPolicyLeaf, meshPolicyManifest, meshPolicyRoot, verifyMeshPolicyCheckpoint, type MeshPolicyWitness } from './meshCheckpoint';
import type { VerifiedGroupRecord } from './verifiedAgentEnrollment';

const localE2e = process.env.RUN_MESH_CHECKPOINT_ANVIL === '1' ? it : it.skip;

localE2e('reads a private roster proof through the product verifier on a disposable loopback Anvil chain', async () => {
  const require = createRequire(import.meta.url);
  const solc = require(process.env.MESH_SOLC_MODULE || 'solc');
  const sourcePath = resolve(process.cwd(), '../../docs/research/mesh-checkpoint/MeshCheckpoint.sol');
  const source = await readFile(sourcePath, 'utf8');
  const compiled = JSON.parse(solc.compile(JSON.stringify({
    language: 'Solidity', sources: { 'MeshCheckpoint.sol': { content: source } },
    settings: { outputSelection: { '*': { '*': ['abi', 'evm.bytecode.object'] } } },
  })));
  expect(compiled.errors?.filter((issue: { severity: string }) => issue.severity === 'error') ?? []).toHaveLength(0);
  const artifact = compiled.contracts['MeshCheckpoint.sol'].MeshCheckpoint;
  const portProbe = createServer();
  portProbe.listen(0, '127.0.0.1');
  await once(portProbe, 'listening');
  const address = portProbe.address();
  if (!address || typeof address === 'string') throw new Error('Could not reserve a loopback port.');
  const port = address.port;
  await new Promise<void>((resolveClose, reject) => portProbe.close(error => error ? reject(error) : resolveClose()));
  const rpcUrl = `http://127.0.0.1:${port}`;
  const chainProcess = spawn(process.env.MESH_ANVIL || 'anvil', ['--host', '127.0.0.1', '--port', String(port), '--silent', '--slots-in-an-epoch', '1'], {
    stdio: 'ignore', detached: true,
  });
  const stopped = once(chainProcess, 'exit');
  const transport = http(rpcUrl, { retryCount: 0, timeout: 2500 });
  const publicClient = createPublicClient({ chain: foundry, transport });
  const walletClient = createWalletClient({ chain: foundry, transport });
  try {
    let accountAddresses: readonly `0x${string}`[] | undefined;
    for (let attempt = 0; attempt < 80; attempt++) {
      try { accountAddresses = await walletClient.getAddresses(); break; }
      catch (error) {
        if (attempt === 79) throw error;
        await delay(50);
      }
    }
    assert.ok(accountAddresses && accountAddresses.length >= 2, 'Anvil should expose disposable local accounts');
    const [publisher, otherPublisher] = accountAddresses;
    const deployment = await walletClient.deployContract({ account: publisher, abi: artifact.abi, bytecode: `0x${artifact.evm.bytecode.object}` });
    const deployedReceipt = await publicClient.waitForTransactionReceipt({ hash: deployment });
    assert.equal(deployedReceipt.status, 'success');
    const contractAddress = deployedReceipt.contractAddress;
    assert.ok(contractAddress);
    const record = {
      groupId: 'synthetic-checkpoint-group', membershipEpoch: 11,
      members: [{ agentId: 'synthetic-agent', deviceKeyId: 'synthetic-device', ownerKeyId: 'synthetic-owner',
        scopes: ['presence'], revoked: false, invitation: { issuerKeyId: 'synthetic-issuer', expiresAt: 9_999_999_999_999 } }],
    } as unknown as VerifiedGroupRecord;
    const pins = { chainId: foundry.id, rpcUrl, contractAddress, publisherAddress: publisher };
    const witness: MeshPolicyWitness = {
      protocol: 'permagent-mesh-policy-witness-v1', groupId: record.groupId, membershipEpoch: record.membershipEpoch,
      revision: 1, salt: `0x${'5a'.repeat(32)}`, siblings: [{ side: 'left', hash: `0x${'c3'.repeat(32)}` }],
    };
    const root = meshPolicyRoot(meshPolicyLeaf(pins, witness, meshPolicyManifest(record)), witness.siblings);
    const zero = zeroHash;
    const advance = async (account: `0x${string}`, expectedRevision: bigint, previous: Hex, next: Hex) => {
      const { request } = await publicClient.simulateContract({
        address: contractAddress, abi: artifact.abi, account, functionName: 'advance', args: [expectedRevision, previous, next],
      });
      const hash = await walletClient.writeContract(request);
      const receipt = await publicClient.waitForTransactionReceipt({ hash });
      assert.equal(receipt.status, 'success');
    };
    const mineFinalityWindow = async () => {
      const response = await fetch(rpcUrl, { method: 'POST', headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'anvil_mine', params: ['0x64'] }) });
      const payload = await response.json() as { error?: { message?: string } };
      if (!response.ok || payload.error) throw new Error(`Local Anvil mining failed: ${payload.error?.message ?? response.statusText}`);
    };
    await advance(publisher, 0n, zero, root);
    await mineFinalityWindow();
    const result = await verifyMeshPolicyCheckpoint({ record, pins, witnessSource: JSON.stringify(witness) });
    expect(result).toMatchObject({ ok: true, chainId: foundry.id, revision: 1 });

    await expect(verifyMeshPolicyCheckpoint({ record, pins: { ...pins, chainId: foundry.id + 1 }, witnessSource: JSON.stringify(witness) }))
      .rejects.toThrow(/chain ID mismatch/);
    await expect(verifyMeshPolicyCheckpoint({ record, pins: { ...pins, contractAddress: otherPublisher }, witnessSource: JSON.stringify(witness) }))
      .rejects.toThrow(/no code/);
    await expect(verifyMeshPolicyCheckpoint({ record, pins: { ...pins, publisherAddress: otherPublisher }, witnessSource: JSON.stringify(witness) }))
      .rejects.toThrow(/revision 1 is stale/);
    await expect(verifyMeshPolicyCheckpoint({ record: { ...record, membershipEpoch: 12 }, pins, witnessSource: JSON.stringify(witness) }))
      .rejects.toThrow(/stale for the current local roster/);

    const nextRoot = keccak256(encodeAbiParameters([{ type: 'bytes32' }, { type: 'bytes32' }], [root, `0x${'44'.repeat(32)}`]));
    await advance(publisher, 1n, root, nextRoot);
    await mineFinalityWindow();
    await expect(verifyMeshPolicyCheckpoint({ record, pins, witnessSource: JSON.stringify(witness) }))
      .rejects.toThrow(/revision 1 is stale/);

    if (process.env.MESH_CHECKPOINT_RECEIPT) {
      const receiptPath = resolve(process.cwd(), process.env.MESH_CHECKPOINT_RECEIPT);
      await mkdir(dirname(receiptPath), { recursive: true });
      await writeFile(receiptPath, `${JSON.stringify({
        environment: 'disposable Anvil on 127.0.0.1', chainId: result.chainId,
        readOnlyVerifier: 'product verifyMeshPolicyCheckpoint service',
        finality: 'Anvil started with one slot per epoch and mined a local finality window; product verifier read the finalized RPC tag and rechecked that block hash.',
        contract: 'local synthetic deployment', publisher: 'local disposable account',
        verifiedRevision: result.revision, finalizedBlockNumber: result.finalizedBlockNumber,
        finalizedBlockHash: result.finalizedBlockHash,
        checks: ['finalized-tag read', 'chain ID pin', 'contract-code pin', 'publisher pin', 'current roster and epoch binding', 'salted inclusion proof', 'stale checkpoint rejection'],
        excluded: ['external RPC', 'public chain', 'private roster or salt in any transaction', 'offline member admission', 'product compute dispatch'],
      }, null, 2)}\n`);
    }
  } finally {
    if (chainProcess.pid) process.kill(-chainProcess.pid, 'SIGTERM');
    await Promise.race([stopped, delay(3000)]);
    if (chainProcess.exitCode === null && chainProcess.pid) {
      process.kill(-chainProcess.pid, 'SIGKILL');
      await Promise.race([stopped, delay(1000)]);
    }
  }
}, 30_000);
