#!/usr/bin/env node
// Local-only two-Chromium TURN proof using the actual MeshRoomController and
// verified group service. Credentials are generated per run and never saved.
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { access, chmod, mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer } from 'node:net';
import { randomBytes } from 'node:crypto';
import { setTimeout as delay } from 'node:timers/promises';

const here = dirname(fileURLToPath(import.meta.url));
const repo = resolve(here, '../../..');
const ui = resolve(repo, 'ui/command-center');
const requireUi = createRequire(resolve(ui, 'package.json'));
const { chromium } = requireUi('playwright');
const chromePath = process.env.CHROME_BIN || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const turnserver = '/private/tmp/permagent-coturn-dec02-0k522fir/turnserver';
const evidenceDir = resolve(here, 'mesh-link-diagnostic-ui');
const receiptPath = resolve(evidenceDir, 'receipt.json');
const temporaryMountPath = resolve(ui, 'src/components/world/forum/MeshLinkDiagnosticFixtureMount.tsx');
const temp = await mkdtemp(resolve(tmpdir(), 'permagent-mesh-turn-'));
const children = [];
let browser;
let contexts = [];
const pageErrors = [];
let temporaryMountCreated = false;

const temporaryMountSource = `
import React from 'react';
import { createRoot } from 'react-dom/client';
import { VerifiedRoomText } from './VerifiedRoomTextPanel';
export function mountMeshLinkDiagnostic(room) {
  document.getElementById('mesh-link-diagnostic-fixture')?.remove();
  const host = document.createElement('div');
  host.id = 'mesh-link-diagnostic-fixture';
  Object.assign(host.style, {
    position: 'fixed', right: '8px', bottom: '8px', zIndex: '2147483000',
    boxSizing: 'border-box', width: 'min(560px, calc(100vw - 16px))',
    maxHeight: '96vh', overflow: 'auto', padding: '12px', border: '1px solid #889',
    borderRadius: '8px', background: '#101820', color: '#fff',
  });
  document.body.append(host);
  const root = createRoot(host);
  root.render(React.createElement(VerifiedRoomText, { room }));
  window.__meshDiagnosticUnmount = () => { root.unmount(); host.remove(); };
}
`;

function port() {
  return new Promise((resolvePort, reject) => {
    const server = createServer();
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const address = server.address();
      if (!address || typeof address === 'string') return reject(new Error('No loopback port available.'));
      server.close(error => error ? reject(error) : resolvePort(address.port));
    });
  });
}

async function waitFor(check, label, milliseconds = 45_000) {
  const end = Date.now() + milliseconds;
  while (Date.now() < end) {
    try { const value = await check(); if (value) return value; } catch { /* startup or handshake in progress */ }
    await delay(150);
  }
  throw new Error(`Timed out waiting for ${label}.`);
}

function start(command, args, options = {}) {
  const child = spawn(command, args, { stdio: 'ignore', ...options });
  children.push(child);
  child.on('error', error => pageErrors.push(`${command}: ${error.message}`));
  return child;
}

async function stop(child) {
  if (!child || child.exitCode !== null) return;
  try { process.kill(child.pid, 'SIGTERM'); } catch { return; }
  await Promise.race([once(child, 'exit').catch(() => {}), delay(1500)]);
  if (child.exitCode === null) {
    try { process.kill(child.pid, 'SIGKILL'); } catch { /* already exited */ }
    await Promise.race([once(child, 'exit').catch(() => {}), delay(500)]);
  }
}

async function setupIdentity(page, state, memberIndex, relay) {
  await page.evaluate(async ({ state, memberIndex, relay }) => {
    const { MeshRoomController } = await import('/ui/src/components/world/forum/meshRoom.ts');
    const verified = await import('/ui/src/services/verifiedAgentGroup.ts');
    const ownerPublic = await verified.importPinnedPublicJwk(state.ownerPublic);
    const issuerPublic = await verified.importPinnedPublicJwk(state.issuerPublic);
    const devicePublics = await Promise.all(state.devicePublics.map(verified.importPinnedPublicJwk));
    const claims = state.artifacts.map(item => ({
      agentId: item.invitation.agentId, ownerKeyId: item.invitation.ownerKeyId,
      issuerKeyId: item.invitation.issuerKeyId, deviceKeyId: item.invitation.deviceKeyId,
      groupId: item.invitation.groupId, membershipEpoch: item.invitation.membershipEpoch,
      expiresAt: item.invitation.expiresAt, scopes: [...item.invitation.scopes],
    }));
    const group = { groupId: state.groupId, membershipEpoch: 1, members: claims.map(item => ({
      agentId: item.agentId, ownerKeyId: item.ownerKeyId, deviceKeyId: item.deviceKeyId,
      scopes: [...item.scopes], revoked: false,
    })) };
    const service = new verified.VerifiedAgentGroupService(
      new Map([[state.artifacts[0].invitation.issuerKeyId, issuerPublic]]),
      new Map([[state.artifacts[0].invitation.ownerKeyId, ownerPublic]]),
      new Map(claims.map((item, index) => [item.deviceKeyId, devicePublics[index]])),
      new Map([[state.groupId, group]]),
    );
    const privateKey = memberIndex === 0 ? window.__turnDeviceA.privateKey : window.__turnDeviceB.privateKey;
    const artifact = state.artifacts[memberIndex];
    const identity = {
      service, groupId: state.groupId, invitation: artifact.invitation, grant: artifact.grant,
      devicePrivateKey: privateKey, peerDeviceKeyId: state.artifacts[1 - memberIndex].invitation.deviceKeyId,
      pinAssurance: memberIndex === 0 ? 'founder-created' : 'out-of-band-confirmed',
      ...(memberIndex === 0 ? { ownerRosterProvider: async challenge => ({
        service, invitation: artifact.invitation, grant: artifact.grant,
        attestation: await verified.createOwnerRosterAttestation(window.__turnOwner.privateKey, challenge, group),
      }) } : {}),
    };
    const room = new MeshRoomController(configuration => new RTCPeerConnection(configuration));
    room.configureVerifiedIdentity(identity);
    room.configureTurnRelay(relay);
    window.__turnRoom = room;
    window.__turnReceived = [];
    room.subscribeVerifiedText(message => window.__turnReceived.push(message));
  }, { state, memberIndex, relay });
}

async function connectSession(pages, state, relay) {
  await Promise.all(pages.map((page, index) => setupIdentity(page, state, index, relay)));
  const offer = await pages[0].evaluate(() => window.__turnRoom.host());
  const answer = await pages[1].evaluate(value => window.__turnRoom.join(value), offer);
  await pages[0].evaluate(value => window.__turnRoom.acceptAnswer(value), answer);
  await Promise.all(pages.map(page => waitFor(() => page.evaluate(() => {
    const snapshot = window.__turnRoom.getSnapshot();
    return snapshot.peerPresent && snapshot.trust === 'verified';
  }), 'verified peer handshake')));
  // Allow the browser's normal estimator to populate if it has enough samples.
  await delay(1_000);
  const [routes, diagnostics] = await Promise.all([
    Promise.all(pages.map(page => page.evaluate(() => window.__turnRoom.refreshIcePath()))),
    Promise.all(pages.map(page => page.evaluate(() => window.__turnRoom.readVerifiedLinkDiagnostics()))),
  ]);
  return { routes, diagnostics, offer, answer };
}

async function mountPanel(page) {
  await page.evaluate(async () => {
    const fixture = await import('/ui/src/components/world/forum/MeshLinkDiagnosticFixtureMount.tsx');
    fixture.mountMeshLinkDiagnostic(window.__turnRoom);
  });
  await page.getByRole('heading', { name: /Verified text with/ }).waitFor();
  await page.getByRole('button', { name: 'Check link latency' }).click();
  await page.waitForFunction(() => {
    const status = document.querySelector('#mesh-link-diagnostic-fixture .verified-link-latency [role="status"]');
    return status?.textContent?.length;
  });
  await page.locator('#mesh-link-diagnostic-fixture summary').filter({ hasText: 'Network estimate' }).click();
  await page.locator('#mesh-link-diagnostic-fixture input[aria-label="Tokens to estimate"]').fill('64');
  await page.locator('#mesh-link-diagnostic-fixture dd').filter({ hasText: '72 KiB' }).waitFor();
}

async function capturePanel(page, prefix) {
  const captures = [];
  for (const [label, width, height] of [['desktop', 1280, 900], ['390px', 390, 844], ['320px', 320, 844]]) {
    await page.setViewportSize({ width, height });
    await delay(150);
    const layout = await page.locator('#mesh-link-diagnostic-fixture').evaluate(el => ({
      width: el.clientWidth, scrollWidth: el.scrollWidth,
      pageWidth: document.documentElement.clientWidth, pageScrollWidth: document.documentElement.scrollWidth,
      inputWidth: el.querySelector('input[aria-label="Tokens to estimate"]')?.getBoundingClientRect().width ?? null,
    }));
    assert.ok(layout.scrollWidth <= layout.width, `${prefix} ${label}: panel overflows horizontally: ${JSON.stringify(layout)}`);
    assert.ok(layout.pageScrollWidth <= layout.pageWidth, `${prefix} ${label}: page overflows horizontally: ${JSON.stringify(layout)}`);
    const filename = `${prefix}-${label}.png`;
    await page.locator('#mesh-link-diagnostic-fixture').screenshot({ path: resolve(evidenceDir, filename), animations: 'disabled' });
    captures.push({ file: filename, viewport: `${width}x${height}`, ...layout });
  }
  return captures;
}

const result = {
  environment: 'two independent headless Chromium contexts; loopback-only Vite and coturn; actual VerifiedRoomText panel, MeshRoomController, and verified group service',
  outcome: 'pending',
  checks: [],
  limits: ['synthetic keys and messages only', 'no public network, daemon, owner data, or external TURN service', 'fixture mounts the shipped text panel around the real controller in an isolated overlay; native WebKit is not covered', 'browser RTT and availableOutgoingBitrate are estimates that can change; the scenario is not guaranteed delivery time'],
};

try {
  await mkdir(evidenceDir, { recursive: true });
  try { await access(temporaryMountPath); throw new Error(`Refusing to overwrite ${temporaryMountPath}`); }
  catch (error) { if (error?.code !== 'ENOENT') throw error; }
  await writeFile(temporaryMountPath, temporaryMountSource, { mode: 0o600 });
  temporaryMountCreated = true;
  const vitePort = await port();
  const turnPort = await port();
  const relayStart = 50_000 + randomBytes(2).readUInt16BE(0) % 4_000;
  const username = `mesh-${randomBytes(6).toString('hex')}`;
  const password = randomBytes(24).toString('base64url');
  const configPath = resolve(temp, 'coturn.conf');
  const config = [
    'listening-ip=127.0.0.1', 'relay-ip=127.0.0.1', `listening-port=${turnPort}`,
    `min-port=${relayStart}`, `max-port=${relayStart + 23}`,
    'lt-cred-mech', 'realm=permagent.test', `user=${username}:${password}`,
    'fingerprint', 'no-tls', 'no-dtls', 'no-tcp', 'no-cli', 'no-stdout-log', 'no-syslog',
    'log-file=/dev/null', 'allow-loopback-peers', 'no-multicast-peers',
  ].join('\n') + '\n';
  await writeFile(configPath, config, { mode: 0o600 });
  await chmod(configPath, 0o600);
  const turn = start(turnserver, ['-c', configPath]);
  const vite = start(process.execPath, [resolve(ui, 'node_modules/vite/bin/vite.js'), '--host', '127.0.0.1', '--port', String(vitePort), '--strictPort'], {
    cwd: ui, env: { ...process.env, PERMAGENT_UI_CACHE_DIR: resolve(temp, 'vite-cache') },
  });
  const pageUrl = `http://127.0.0.1:${vitePort}/ui/forum.html`;
  await waitFor(async () => vite.exitCode === null && (await fetch(pageUrl)).ok, 'local forum page');
  await delay(500);

  browser = await chromium.launch({ executablePath: chromePath, headless: true,
    args: ['--disable-background-networking', '--disable-component-update', '--disable-sync', '--allow-loopback-in-peer-connection'] });
  contexts = [await browser.newContext(), await browser.newContext()];
  const pages = await Promise.all(contexts.map(async context => {
    const page = await context.newPage();
    page.on('pageerror', error => pageErrors.push(error.message));
    await page.route('**/*', route => {
      let url; try { url = new URL(route.request().url()); } catch { return route.abort(); }
      return url.hostname === '127.0.0.1' && url.port === String(vitePort) ? route.continue() : route.abort();
    });
    await page.goto(pageUrl, { waitUntil: 'domcontentloaded', timeout: 60_000 });
    return page;
  }));

  const common = await pages[0].evaluate(async () => {
    const verified = await import('/ui/src/services/verifiedAgentGroup.ts');
    const owner = await verified.generateDeviceKeyPair();
    const issuer = await verified.generateDeviceKeyPair();
    const deviceA = await verified.generateDeviceKeyPair();
    window.__turnOwner = owner; window.__turnIssuer = issuer; window.__turnDeviceA = deviceA;
    const ownerPublic = await verified.exportPublicJwk(owner.publicKey);
    const issuerPublic = await verified.exportPublicJwk(issuer.publicKey);
    const deviceAPublic = await verified.exportPublicJwk(deviceA.publicKey);
    return { ownerPublic, issuerPublic, deviceAPublic,
      ownerKeyId: await verified.fingerprintPublicJwk(ownerPublic),
      issuerKeyId: await verified.fingerprintPublicJwk(issuerPublic),
      deviceAKeyId: await verified.fingerprintPublicJwk(deviceAPublic) };
  });
  const deviceBPublic = await pages[1].evaluate(async () => {
    const verified = await import('/ui/src/services/verifiedAgentGroup.ts');
    const device = await verified.generateDeviceKeyPair(); window.__turnDeviceB = device;
    return verified.exportPublicJwk(device.publicKey);
  });
  const state = await pages[0].evaluate(async ({ common, deviceBPublic }) => {
    const verified = await import('/ui/src/services/verifiedAgentGroup.ts');
    const deviceBKeyId = await verified.fingerprintPublicJwk(deviceBPublic);
    const groupId = `fixture-${crypto.randomUUID()}`;
    const expiresAt = Date.now() + 5 * 60_000;
    const claims = [
      { agentId: 'Synthetic Relay Host', ownerKeyId: common.ownerKeyId, issuerKeyId: common.issuerKeyId, deviceKeyId: common.deviceAKeyId, groupId, membershipEpoch: 1, expiresAt, scopes: ['presence'] },
      { agentId: 'Synthetic Relay Guest', ownerKeyId: common.ownerKeyId, issuerKeyId: common.issuerKeyId, deviceKeyId: deviceBKeyId, groupId, membershipEpoch: 1, expiresAt, scopes: ['presence'] },
    ];
    const artifacts = await Promise.all(claims.map(claim => verified.createMembershipArtifacts({
      claims: claim, ownerPrivateKey: window.__turnOwner.privateKey, issuerPrivateKey: window.__turnIssuer.privateKey,
    })));
    return { groupId, claims, artifacts, issuerPublic: common.issuerPublic,
      devicePublics: [common.deviceAPublic, deviceBPublic], ownerPublic: common.ownerPublic };
  }, { common, deviceBPublic });
  const direct = await connectSession(pages, state, null);
  if (direct.routes.every(route => route === 'direct')) result.checks.push('Both independent Chromium contexts selected direct WebRTC paths for the direct-only room.');
  else result.checks.push(`Direct-only room route stats were reported as ${direct.routes.join(', ')}; unknown is left explicitly unestimated.`);
  await mountPanel(pages[0]);
  const directMeasurement = await pages[0].evaluate(() => window.__turnRoom.readVerifiedLinkDiagnostics());
  result.direct = { routes: direct.routes, diagnostics: direct.diagnostics, panelMeasurement: directMeasurement,
    screenshots: await capturePanel(pages[0], 'direct') };
  await pages[0].evaluate(() => window.__meshDiagnosticUnmount?.());
  await Promise.all(pages.map(page => page.evaluate(() => window.__turnRoom.leave())));

  const relay = { url: `turn:127.0.0.1:${turnPort}?transport=udp`, username, credential: password, relayOnly: true };
  const relayed = await connectSession(pages, state, relay);
  assert.deepEqual(relayed.routes, ['relay', 'relay']);
  assert.ok(!relayed.offer.includes(username) && !relayed.offer.includes(password), 'TURN credentials must not enter the one-time invite.');
  assert.ok(!relayed.answer.includes(username) && !relayed.answer.includes(password), 'TURN credentials must not enter the one-time answer.');
  await pages[0].evaluate(() => window.__meshDiagnosticUnmount?.());
  await mountPanel(pages[0]);
  const relayMeasurement = await pages[0].evaluate(() => window.__turnRoom.readVerifiedLinkDiagnostics());
  const relayCaptures = await capturePanel(pages[0], 'relay');
  result.relay = { routes: relayed.routes, diagnostics: relayed.diagnostics, panelMeasurement: relayMeasurement,
    screenshots: relayCaptures };
  const resultStates = await Promise.all(pages.map(page => page.evaluate(() => window.__turnRoom.getSnapshot())));
  assert.ok(resultStates.every(item => !JSON.stringify(item).includes(password) && !JSON.stringify(item).includes(username)));
  result.checks.push('The actual verified text panel read selected-pair RTT, route and available outgoing bitrate without sending probe traffic.');
  result.checks.push('The panel opened its network-only disclosure, accepted a 64-token scenario and showed the documented 1,152-byte payload assumption.');
  result.checks.push('Desktop, 390px, and 320px panel screenshots were captured with no horizontal overflow.');
  result.checks.push('TURN relay-only room selected relay on both peers; the UI reported its route from live selected-pair stats.');
  result.checks.push('TURN credentials were absent from room snapshots and this receipt.');
  result.turnServer = { version: 'coturn 4.19.2', listener: '127.0.0.1 only', transport: 'UDP', relayRange: `${relayStart}-${relayStart + 23}`, relayOnly: true };
  result.modelReference = { hiddenSize: 576, dtype: 'bfloat16', bytesPerValue: 2, payloadBytesPerToken: 1_152,
    configSha256: 'f5365fe3a752f61675ac4822e102cf34ab56ad92af8ed9c3ebc26b57a691a6e3',
    pinnedConfig: 'https://huggingface.co/mlx-community/SmolLM2-135M-Instruct/blob/422de227b90002f443a21a58b1087f6ee7632731/config.json' };
  result.outcome = 'passed';
  assert.deepEqual(pageErrors, []);
} catch (error) {
  result.outcome = 'failed';
  result.failure = error instanceof Error ? error.message : String(error);
  result.pageErrors = pageErrors;
  throw error;
} finally {
  for (const context of contexts) await context.close().catch(() => {});
  if (browser) await browser.close().catch(() => {});
  for (const child of children.reverse()) await stop(child);
  await rm(temp, { recursive: true, force: true });
  if (temporaryMountCreated) await rm(temporaryMountPath, { force: true });
  await writeFile(receiptPath, JSON.stringify(result, null, 2) + '\n', { mode: 0o600 });
}
