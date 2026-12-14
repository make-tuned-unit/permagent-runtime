#!/usr/bin/env node
// Isolated browser-to-local-Anvil proof for the actual Solar Forum controls.
// Uses a fresh Playwright Chrome profile, a Vite port and Anvil RPC port bound
// to loopback only. It never contacts the daemon or an external RPC/provider.
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'node:net';
import { randomBytes } from 'node:crypto';
import { setTimeout as delay } from 'node:timers/promises';

const here = dirname(fileURLToPath(import.meta.url));
const repo = resolve(here, '../../..');
const ui = resolve(repo, 'ui/command-center');
const ledgerTemp = (await readFile('/private/tmp/permagent-mesh-ledger-tempdir', 'utf8')).trim();
const requireUi = createRequire(resolve(ui, 'package.json'));
const requireLedger = createRequire(resolve(ledgerTemp, 'package.json'));
const { chromium } = requireUi('playwright');
const { createPublicClient, createWalletClient, encodeAbiParameters, http, keccak256, zeroHash } = requireUi('viem');
const { foundry } = requireUi('viem/chains');
const solc = requireLedger('solc');

const chromePath = process.env.CHROME_BIN || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const viteDaemonProxyPrefixes = ['/api', '/sessions', '/reply', '/agent', '/permagent', '/events', '/config', '/status',
  '/integrations', '/gateway', '/tunnel', '/schedule', '/activity', '/voice', '/pair', '/sse-token'];
const evidenceDir = resolve(here, 'verified-agora-checkpoint-ui');
const profileDir = await mkdtemp(resolve(tmpdir(), 'permagent-checkpoint-chrome-'));
const viteCacheDir = await mkdtemp(resolve(tmpdir(), 'permagent-checkpoint-vite-cache-'));
const children = [];
let context;
let pageRef;
let cleanupErrors = [];

function freePort() {
  return new Promise((resolvePort, reject) => {
    const server = createServer();
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const address = server.address();
      if (!address || typeof address === 'string') return reject(new Error('Could not reserve loopback port.'));
      const port = address.port;
      server.close(error => error ? reject(error) : resolvePort(port));
    });
  });
}

async function waitFor(test, label, attempts = 120) {
  for (let index = 0; index < attempts; index++) {
    try { const value = await test(); if (value) return value; }
    catch { /* process may still be starting */ }
    await delay(100);
  }
  throw new Error(`Timed out waiting for ${label}.`);
}

function start(command, args, options = {}) {
  const child = spawn(command, args, { stdio: 'ignore', ...options });
  child.on('error', error => { cleanupErrors.push(`${command}: ${error.message}`); });
  children.push(child);
  return child;
}

async function stop(child) {
  if (!child || child.exitCode !== null) return;
  try { process.kill(child.pid, 'SIGTERM'); } catch { return; }
  await Promise.race([once(child, 'exit').catch(() => {}), delay(1500)]);
  if (child.exitCode === null) {
    try { process.kill(child.pid, 'SIGKILL'); } catch { /* exited */ }
    await Promise.race([once(child, 'exit').catch(() => {}), delay(500)]);
  }
}

function publicRecordOnly(record) {
  assert.ok(record && typeof record.groupId === 'string' && Array.isArray(record.members));
  return {
    groupId: record.groupId,
    membershipEpoch: record.membershipEpoch,
    members: record.members.map(member => ({
      agentId: member.agentId,
      deviceKeyId: member.deviceKeyId,
      ownerKeyId: member.ownerKeyId,
      issuerKeyId: member.invitation?.issuerKeyId,
      scopes: [...member.scopes],
      expiresAt: member.invitation?.expiresAt,
      revoked: member.revoked,
    })),
  };
}

function manifest(record) {
  const members = record.members.map(member => ({
    agentId: member.agentId,
    deviceKeyId: member.deviceKeyId,
    ownerKeyId: member.ownerKeyId,
    issuerKeyId: member.issuerKeyId,
    scopes: [...member.scopes].sort(),
    expiresAt: member.expiresAt,
    revoked: member.revoked,
  })).sort((a, b) => a.deviceKeyId.localeCompare(b.deviceKeyId));
  return JSON.stringify({ protocol: 'permagent-private-group-policy-v1', groupId: record.groupId,
    membershipEpoch: record.membershipEpoch, members });
}

function leaf(pins, witness, rosterManifest) {
  return keccak256(encodeAbiParameters(
    [{ type: 'uint256' }, { type: 'address' }, { type: 'address' }, { type: 'uint64' }, { type: 'bytes32' }, { type: 'string' }],
    [BigInt(pins.chainId), pins.contractAddress, pins.publisherAddress, BigInt(witness.revision), witness.salt, rosterManifest],
  ));
}

async function readLocalRecord(page) {
  return page.evaluate(async () => {
    const db = await new Promise((resolveDb, reject) => {
      const req = indexedDB.open('permagent-verified-groups-v1', 1);
      req.onsuccess = () => resolveDb(req.result);
      req.onerror = () => reject(req.error);
    });
    const records = await new Promise((resolveRows, reject) => {
      const req = db.transaction('groups', 'readonly').objectStore('groups').getAll();
      req.onsuccess = () => resolveRows(req.result);
      req.onerror = () => reject(req.error);
    });
    db.close();
    if (!Array.isArray(records) || records.length !== 1) throw new Error(`Expected one locally created group, found ${records?.length ?? 'none'}.`);
    const record = records[0];
    return {
      groupId: record.groupId,
      membershipEpoch: record.membershipEpoch,
      members: record.members.map(member => ({
        agentId: member.agentId, deviceKeyId: member.deviceKeyId, ownerKeyId: member.ownerKeyId,
        issuerKeyId: member.invitation?.issuerKeyId, scopes: [...member.scopes],
        expiresAt: member.invitation?.expiresAt, revoked: member.revoked,
      })),
    };
  });
}

const result = {
  environment: 'actual /ui/forum.html in isolated Playwright Chromium profile; loopback Vite and ephemeral local Anvil only',
  entry: 'UI-created local owner group in IndexedDB; witness manifest built from public fields of that actual local record',
  checks: [],
  excluded: ['daemon/API proxy', 'owner browser profile', 'external RPC', 'public chain', 'real group identities', 'signing or deployment outside ephemeral Anvil'],
};

try {
  await rm(evidenceDir, { recursive: true, force: true });
  await mkdir(evidenceDir, { recursive: true });
  const vitePort = await freePort();
  const anvilPort = await freePort();
  const rpcUrl = `http://127.0.0.1:${anvilPort}`;
  const viteUrl = `http://127.0.0.1:${vitePort}/ui/forum.html`;
  const chainBin = resolve(ledgerTemp, 'node_modules/.bin/anvil');

  const sourcePath = resolve(repo, 'docs/research/mesh-checkpoint/MeshCheckpoint.sol');
  const source = await readFile(sourcePath, 'utf8');
  const compiled = JSON.parse(solc.compile(JSON.stringify({ language: 'Solidity',
    sources: { 'MeshCheckpoint.sol': { content: source } },
    settings: { outputSelection: { '*': { '*': ['abi', 'evm.bytecode.object'] } } },
  })));
  const errors = compiled.errors?.filter(issue => issue.severity === 'error') ?? [];
  assert.equal(errors.length, 0, errors.map(issue => issue.formattedMessage).join('\n'));
  const artifact = compiled.contracts['MeshCheckpoint.sol'].MeshCheckpoint;

  const vite = start(process.execPath, [resolve(ui, 'node_modules/vite/bin/vite.js'), '--host', '127.0.0.1', '--port', String(vitePort), '--strictPort'], {
    cwd: ui, env: { ...process.env, PERMAGENT_UI_CACHE_DIR: viteCacheDir },
  });
  const anvil = start(chainBin, ['--host', '127.0.0.1', '--port', String(anvilPort), '--silent', '--slots-in-an-epoch', '1'], { detached: true });
  await waitFor(async () => (await fetch(viteUrl)).ok, 'isolated Vite forum page');
  const transport = http(rpcUrl, { retryCount: 0, timeout: 3000 });
  const publicClient = createPublicClient({ chain: foundry, transport });
  const walletClient = createWalletClient({ chain: foundry, transport });
  let accounts;
  for (let attempt = 0; attempt < 100; attempt++) {
    try { accounts = await walletClient.getAddresses(); break; }
    catch (error) { if (attempt === 99) throw error; await delay(50); }
  }
  assert.ok(accounts?.length >= 2, 'Anvil exposes disposable deterministic fixture accounts.');
  const [publisher] = accounts;
  const deployHash = await walletClient.deployContract({ account: publisher, abi: artifact.abi, bytecode: `0x${artifact.evm.bytecode.object}` });
  const deployed = await publicClient.waitForTransactionReceipt({ hash: deployHash });
  assert.equal(deployed.status, 'success');
  assert.ok(deployed.contractAddress);

  context = await chromium.launchPersistentContext(profileDir, {
    executablePath: chromePath,
    headless: true,
    viewport: { width: 1440, height: 1100 },
    args: ['--disable-background-networking', '--disable-component-update', '--disable-sync'],
  });
  const page = context.pages()[0] ?? await context.newPage();
  pageRef = page;
  await page.route('**/*', route => {
    let url;
    try { url = new URL(route.request().url()); } catch { return route.abort(); }
    const isViteProxyPath = url.port === String(vitePort)
      && viteDaemonProxyPrefixes.some(prefix => url.pathname === prefix || url.pathname.startsWith(`${prefix}/`));
    const allowed = !isViteProxyPath && url.hostname === '127.0.0.1'
      && [String(vitePort), String(anvilPort)].includes(url.port);
    return allowed ? route.continue() : route.abort();
  });
  const pageErrors = [];
  page.on('pageerror', error => pageErrors.push(error.message));
  await page.goto(viteUrl, { waitUntil: 'domcontentloaded', timeout: 60_000 });
  await page.getByRole('button', { name: 'Enter Agora', exact: true }).click({ timeout: 60_000 });
  await page.getByText('Verified groups', { exact: true }).waitFor({ timeout: 60_000 });
  await page.getByText('Verified groups', { exact: true }).click();
  await page.getByLabel('Your agent name').fill('Synthetic Checkpoint Owner');
  await page.getByRole('button', { name: 'Create group', exact: true }).click();
  await page.getByRole('status').filter({ hasText: 'Created a local group' }).waitFor({ timeout: 30_000 });
  const group = await readLocalRecord(page);
  assert.equal(group.membershipEpoch, 1);
  assert.equal(group.members.length, 1);
  assert.equal(group.members[0].agentId, 'Synthetic Checkpoint Owner');
  assert.deepEqual(Object.keys(group.members[0]).sort(), ['agentId', 'deviceKeyId', 'expiresAt', 'issuerKeyId', 'ownerKeyId', 'revoked', 'scopes']);
  result.checks.push('Created a founder-owned group through the actual UI; confirmed one real local IndexedDB record at epoch 1. Only public membership fields were read into the harness.');

  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.getByRole('button', { name: 'Enter Agora', exact: true }).click({ timeout: 60_000 });
  await page.getByText('Verified groups', { exact: true }).waitFor({ timeout: 30_000 });
  await page.getByText('Verified groups', { exact: true }).click();
  const checkpoint = page.locator('details[aria-label="Private group policy checkpoint verification"]');
  await checkpoint.waitFor({ timeout: 15_000 });
  await checkpoint.locator('summary').click();

  const pins = { chainId: foundry.id, rpcUrl, contractAddress: deployed.contractAddress, publisherAddress: publisher };
  const witness = { protocol: 'permagent-mesh-policy-witness-v1', groupId: group.groupId,
    membershipEpoch: group.membershipEpoch, revision: 1, salt: `0x${randomBytes(32).toString('hex')}`, siblings: [] };
  const root = leaf(pins, witness, manifest(group));
  const { request } = await publicClient.simulateContract({ address: pins.contractAddress, abi: artifact.abi,
    account: publisher, functionName: 'advance', args: [0n, zeroHash, root] });
  const rootTx = await walletClient.writeContract(request);
  const rootReceipt = await publicClient.waitForTransactionReceipt({ hash: rootTx });
  assert.equal(rootReceipt.status, 'success');
  const mine = await fetch(rpcUrl, { method: 'POST', headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'anvil_mine', params: ['0x64'] }) });
  const minePayload = await mine.json();
  assert.equal(mine.ok, true);
  assert.equal(minePayload.error, undefined);

  await page.getByLabel('Local checkpoint RPC URL').fill(pins.rpcUrl);
  await page.getByLabel('Pinned checkpoint chain ID').fill(String(pins.chainId));
  await page.getByLabel('Pinned checkpoint contract address').fill(pins.contractAddress);
  await page.getByLabel('Pinned checkpoint publisher address').fill(pins.publisherAddress);
  const witnessBox = page.getByLabel('Private roster inclusion witness (JSON)');
  await witnessBox.fill(JSON.stringify(witness));
  await checkpoint.getByRole('button', { name: /check .*checkpoint/i }).click();
  const success = page.getByRole('status').filter({ hasText: /matched publisher revision 1 at finalized block/i });
  await success.waitFor({ timeout: 30_000 });
  result.checks.push('The actual UI accepted four manually entered pins plus a witness derived from the browser-created roster after the local publisher root reached Anvil’s finalized block.');
  result.chain = { chainId: foundry.id, contractAddress: pins.contractAddress, publisherAddress: pins.publisherAddress,
    verifiedRevision: 1, groupEpoch: group.membershipEpoch, groupId: group.groupId,
    finalizedBlockNumber: (await publicClient.getBlock({ blockTag: 'finalized' })).number?.toString() ?? null,
    finality: '100 local blocks mined with --slots-in-an-epoch 1; product UI reader uses finalized tag and checks block hash again.' };
  await witnessBox.fill('');
  await success.scrollIntoViewIfNeeded();
  await page.screenshot({ path: resolve(evidenceDir, 'success.png'), fullPage: false });

  const staleEpoch = { ...witness, membershipEpoch: witness.membershipEpoch + 1 };
  await witnessBox.fill(JSON.stringify(staleEpoch));
  await checkpoint.getByRole('button', { name: /check .*checkpoint/i }).click();
  const epochError = page.getByRole('alert').filter({ hasText: 'Witness is stale for the current local roster epoch.' });
  await epochError.waitFor({ timeout: 15_000 });
  result.checks.push('Actual UI rejected a witness with an incorrect membership epoch before reading the chain.');
  await witnessBox.fill('');
  await epochError.scrollIntoViewIfNeeded();
  await page.screenshot({ path: resolve(evidenceDir, 'wrong-epoch.png'), fullPage: false });

  const staleRevision = { ...witness, revision: 2 };
  await witnessBox.fill(JSON.stringify(staleRevision));
  await checkpoint.getByRole('button', { name: /check .*checkpoint/i }).click();
  const revisionError = page.getByRole('alert').filter({ hasText: /Witness revision 2 is stale; pinned publisher checkpoint is at revision 1/i });
  await revisionError.waitFor({ timeout: 20_000 });
  result.checks.push('Actual UI rejected a witness revision that did not match the pinned publisher’s finalized revision.');
  await witnessBox.fill('');
  await revisionError.scrollIntoViewIfNeeded();
  await page.screenshot({ path: resolve(evidenceDir, 'wrong-revision.png'), fullPage: false });

  assert.deepEqual(pageErrors, [], `Browser reported runtime errors: ${pageErrors.join('; ')}`);
  result.browser = { entry: '/ui/forum.html', browser: 'installed Google Chrome via Playwright', isolatedProfile: true,
    indexedDbGroupCreated: true, ownerPrivateKeyExported: false, externalRequestsAllowed: false,
    viteDaemonProxyPrefixesBlocked: viteDaemonProxyPrefixes, pageErrors };
  result.artifacts = ['success.png', 'wrong-epoch.png', 'wrong-revision.png'];
  await writeFile(resolve(evidenceDir, 'receipt.json'), `${JSON.stringify(result, null, 2)}\n`);
  console.log(JSON.stringify({ ok: true, evidenceDir, checks: result.checks, groupId: group.groupId,
    contractAddress: pins.contractAddress, finalizedBlockNumber: result.chain.finalizedBlockNumber }));
} catch (error) {
  result.error = error instanceof Error ? error.stack ?? error.message : String(error);
  if (pageRef) {
    result.browserFailure = {
      url: pageRef.url(),
      bodyText: await pageRef.locator('body').innerText().catch(() => '').then(text => text.slice(0, 6000)),
    };
    await pageRef.screenshot({ path: resolve(evidenceDir, 'failure.png'), fullPage: false }).catch(() => {});
  }
  await mkdir(evidenceDir, { recursive: true });
  await writeFile(resolve(evidenceDir, 'failed-run.json'), `${JSON.stringify(result, null, 2)}\n`);
  throw error;
} finally {
  if (context) await context.close().catch(error => cleanupErrors.push(`browser close: ${error.message}`));
  for (const child of [...children].reverse()) await stop(child);
  await Promise.all([rm(profileDir, { recursive: true, force: true }), rm(viteCacheDir, { recursive: true, force: true })]);
  if (cleanupErrors.length) console.error(`Cleanup warnings: ${cleanupErrors.join('; ')}`);
}
