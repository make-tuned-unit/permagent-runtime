// Exercise both physical-stage processes and the normal room UI on one Apple Silicon Mac.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { createRequire } from 'node:module';
import { createHash } from 'node:crypto';
import { createServer } from 'node:net';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { setTimeout as delay } from 'node:timers/promises';

const here = dirname(fileURLToPath(import.meta.url)), repo = resolve(here, '../../..');
const ui = resolve(repo, 'ui/command-center');
const { chromium } = createRequire(resolve(ui, 'package.json'))('playwright');
const runtime = process.env.PERMAGENT_MLX_BENCH_DIR;
if (!runtime) throw new Error('Set PERMAGENT_MLX_BENCH_DIR to the provisioned model and venv.');
const chrome = process.env.CHROME_BIN || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const scratch = await mkdtemp('/private/tmp/permagent-split-room-ui-');
const reserve = createServer();
reserve.listen(0, '127.0.0.1');
await once(reserve, 'listening');
const port = reserve.address().port;
await new Promise(done => reserve.close(done));
const origin = 'http://127.0.0.1:' + port;
const processes = [];
let browser;
let visiblePages = [];
const measurementOnly = process.argv.includes('--latency');
const tokenArrivals = [];
const presentationOnly = process.argv.includes('--presentation-only');
const checkWithdrawal = !presentationOnly && !measurementOnly;
const prompt = 'What is 2 + 2? Answer with one number.';
const counters = [0, 1].map(() => ({ admissions: 0, steps: 0, intermediatePrefill: 0, tokens: [], explicitlyClosed: 0 }));
let firstStepAt, lastStepAt;
const errors = [];
function launch(cmd, args, options = {}) {
  const child = spawn(cmd, args, { stdio: ['ignore', 'pipe', 'pipe'], ...options });
  processes.push(child);
  return child;
}
async function waitFor(fn, label, timeout = 60_000) {
  const end = Date.now() + timeout;
  do { const result = await fn(); if (result) return result; await delay(120); } while (Date.now() < end);
  throw new Error('Timed out waiting for ' + label);
}
async function startStage(i) {
  const child = launch(resolve(runtime, 'venv/bin/python'), [resolve(repo, 'scripts/mesh-stage/runner.py'),
    '--role', 'rank' + i, '--model-dir', resolve(runtime, 'model'), '--app-origin', origin]);
  let output = '', err = '';
  child.stdout.on('data', chunk => { output += chunk.toString(); });
  child.stderr.on('data', chunk => { err = (err + chunk.toString()).slice(-1800); });
  return await waitFor(() => {
    if (child.exitCode !== null) throw new Error('Local MLX stage exited: ' + err);
    return output.match(/Connection code  (rank[01]\.[A-Za-z0-9_-]{43})/)?.[1];
  }, 'loaded model stage ' + i, 90_000);
}
try {
  const stages = await Promise.all([startStage(0), startStage(1)]);
  console.log('Both pinned model stages loaded.');
  const vite = launch(process.execPath, [resolve(ui, 'node_modules/vite/bin/vite.js'),
    '--host', '127.0.0.1', '--port', String(port), '--strictPort'], { cwd: ui,
    env: { ...process.env, PERMAGENT_UI_CACHE_DIR: resolve(scratch, 'vite-cache') } });
  vite.stdout.resume(); vite.stderr.resume();
  await waitFor(async () => {
    if (vite.exitCode !== null) throw new Error('Local UI server exited.');
    return fetch(origin + '/ui/forum.html').then(r => r.ok).catch(() => false);
  }, 'Solar Forum');
  browser = await chromium.launch({ executablePath: chrome, headless: true,
    args: ['--disable-background-networking', '--disable-component-update', '--disable-sync', '--allow-loopback-in-peer-connection'] });
  const contexts = [await browser.newContext(), await browser.newContext()];
  const pages = await Promise.all(contexts.map(async (context, i) => {
    const sPort = String(39841 + i);
    await context.route('**/*', route => {
      const u = new URL(route.request().url());
      const source = u.origin === origin && /^\/ui\/|^\/@|^\/node_modules\//.test(u.pathname);
      const stage = u.protocol === 'http:' && u.hostname === '127.0.0.1' && u.port === sPort;
      return source || stage || ['blob:', 'data:'].includes(u.protocol) ? route.continue() : route.abort('blockedbyclient');
    });
    const page = await context.newPage();
    visiblePages.push(page);
    page.setDefaultTimeout(16000);
    page.on('pageerror', err => errors.push(err.message));
    page.on('response', async response => {
      const u = new URL(response.url());
      if (u.port !== sPort || response.request().method() !== 'POST') return;
      try {
        const outgoing = response.request().postDataJSON();
        if (response.status() !== 200) throw new Error(u.pathname + ' ' + JSON.stringify(await response.json()));
        if (i === 1 && (JSON.stringify(outgoing).includes(prompt) || 'prompt' in outgoing)) throw new Error('Raw prompt reached rank 1.');
        if (u.pathname === '/jobs') counters[i].admissions++;
        if (u.pathname.endsWith('/close')) counters[i].explicitlyClosed++;
        if (u.pathname.endsWith('/step')) {
          const observedAt = performance.timeOrigin + performance.now();
          firstStepAt ??= performance.now(); lastStepAt = performance.now();
          counters[i].steps++;
          if (i !== 1) return;
          const data = await response.json();
          if (!outgoing.returnToken) counters[1].intermediatePrefill++;
          if (Number.isInteger(data.tokenId)) {
            counters[1].tokens.push(data.tokenId);
            tokenArrivals.push(observedAt);
          }
        }
      } catch (err) { errors.push(err.message); }
    });
    await page.goto(origin + '/ui/forum.html?campus=1', { waitUntil: 'domcontentloaded' });
    const places = page.getByRole('button', { name: 'Places' });
    if (await places.getAttribute('aria-expanded') !== 'true') await places.click();
    await page.getByRole('radio', { name: 'Mesh gate' }).click();
    await page.getByRole('button', { name: 'Enter Agora' }).click();
    await page.getByText('Verified groups', { exact: true }).click();
    return page;
  }));
  console.log('Two profiles opened the Agora enrollment form.');
  const [owner, peer] = pages.map(p => p.getByRole('region', { name: 'Private friend presence' }));
  const button = (el, name) => el.getByRole('button', { name, exact: true });
  const section = (el, label) => el.locator('summary').filter({ hasText: new RegExp('^' + label + '$') }).click();
  await owner.getByLabel('Your agent name').fill('North');
  await button(owner, 'Create group').click();
  // Compare the fingerprints with independent local public keys from the founder's own profile.
  const pins = await pages[0].evaluate(async () => {
    const enrollment = await import('/ui/src/services/verifiedAgentEnrollment.ts');
    const { fingerprintPublicJwk } = await import('/ui/src/services/verifiedAgentGroup.ts');
    const [record] = await enrollment.loadVerifiedGroups();
    return [await fingerprintPublicJwk(record.ownerPublicJwk), await fingerprintPublicJwk(record.issuerPublicJwk)];
  });
  await section(owner, 'Compute participation');
  await button(owner, 'Grant eligibility to this Mac').click();
  await button(owner, 'Withdraw eligibility for this Mac').waitFor();
  // The owner's eligibility advanced the epoch. Export its current setup from the ordinary UI.
  await button(owner, 'Export group setup').click();
  await owner.getByRole('status').filter({ hasText: 'Exported public group setup' }).waitFor();
  const setup = await owner.getByLabel('Group setup to share privately').inputValue();
  await section(peer, 'Join a group');
  await peer.getByLabel('Public group setup to join').fill(setup);
  await peer.getByLabel('New member agent name or ID').fill('South');
  await peer.getByLabel('Confirmed owner fingerprint').fill(pins[0]);
  await peer.getByLabel('Confirmed issuer fingerprint').fill(pins[1]);
  await button(peer, 'Create device request').click();
  console.log('Founder granted its own device scope. Peer prepared its signed request.');
  const request = await peer.getByLabel('Device enrollment request (share privately)').inputValue();
  await section(owner, 'Manage devices');
  await owner.getByLabel('Approve a device request').fill(request);
  await owner.getByRole('switch', { name: 'Also grant compute eligibility to this device' }).click();
  await button(owner, 'Approve and export member package').click();
  const packet = await owner.getByLabel('Signed member package (share privately)').inputValue();
  await section(peer, 'Import a membership update');
  await peer.getByLabel('Approved package to import').fill(packet);
  await peer.getByLabel('Package owner fingerprint').fill(pins[0]);
  await peer.getByLabel('Package issuer fingerprint').fill(pins[1]);
  await button(peer, 'Import member package or group update').click();
  console.log('Peer imported the founder-approved membership.');
  await section(peer, 'Compute participation');
  for (const [i, form] of [owner, peer].entries()) {
    await button(form, 'Opt in to local compute participation').click();
    await section(form, 'Model runner on this device');
    await form.getByLabel('Runner connection code').fill(stages[i]);
    await button(form, 'Connect runner').click();
    await button(form, 'Disconnect runner').waitFor();
    await form.getByLabel('Peer device to verify').selectOption({ index: 1 });
    await button(form, 'Use verified peer for next room').click();
  }
  console.log('Both local stage connections confirmed.');
  await button(owner, 'Invite a friend').click();
  const offer = await owner.getByLabel('One-time host offer').inputValue();
  await button(peer, 'Join with a code').click();
  await peer.getByLabel('Paste the host’s one-time offer').fill(offer);
  await button(peer, 'Join friend').click();
  await owner.getByLabel('Paste the friend’s answer').fill(await peer.getByLabel('One-time answer for the host').inputValue());
  await button(owner, 'Connect').click();
  await owner.locator('header [role="status"]').filter({ hasText: /^Verified South/ }).waitFor();
  await peer.locator('header [role="status"]').filter({ hasText: /^Verified North/ }).waitFor();
  // Selectors are the labels on the shipped split panel.
  console.log('Both peer devices verified.');
  const sharedModel = owner.locator('summary').filter({ hasText: 'Shared model' });
  await sharedModel.click();
  await owner.getByLabel('Prompt to share').fill(prompt);
  await button(owner, 'Send to peer').click();
  await button(peer, 'Accept and process prompt').waitFor();
  assert.deepEqual(counters.map(x => x.admissions), [0, 0]);
  // Both renderers and the response listener run on one host. Epoch-aligned performance clocks
  // let this fixture exclude human decision time and Playwright's polling delay.
  const expected = '2 + 2 is 4.';
  await owner.locator('section[aria-label="Two-device split inference"]').evaluate((section, answer) => {
    const observer = new MutationObserver(() => {
      const result = section.querySelector('[aria-label="Model response"] p');
      if (result?.textContent.trim() === answer && result.getClientRects().length) {
        window.roomAnswerVisibleAt = performance.timeOrigin + performance.now();
        observer.disconnect();
      }
    });
    observer.observe(section, { subtree: true, childList: true, characterData: true });
  }, expected);
  const accept = button(peer, 'Accept and process prompt');
  await accept.evaluate(element => element.addEventListener('click', () => {
    window.roomAcceptedAt = performance.timeOrigin + performance.now();
  }, { once: true, capture: true }));
  await accept.click();
  console.log('Peer accepted the fresh, typed prompt.');
  await owner.getByText(expected, { exact: true }).waitFor({ timeout: 100_000 });
  await waitFor(() => counters.every(x => x.explicitlyClosed > 0), 'released model caches', 15_000);
  assert.deepEqual(counters.map(x => x.admissions), [1, 1]);
  assert.ok(counters[1].intermediatePrefill > 0 && counters[1].tokens.length > 1);
  const ref = JSON.parse((await readFile(resolve(repo, 'docs/research/mesh-split-bench/pretrained/smollm2-135m-2rank-shard-only.jsonl'), 'utf8')).split('\n')[1]);
  const rows = ref.measurements.prompts;
  const serial = (Array.isArray(rows) ? rows : Object.values(rows)).find(r => r.prompt === prompt);
  assert.equal(serial.serialText, expected);
  const acceptedAt = await pages[1].evaluate(() => window.roomAcceptedAt);
  const answerVisibleAt = await pages[0].evaluate(() => window.roomAnswerVisibleAt);
  assert.ok(Number.isFinite(acceptedAt) && Number.isFinite(answerVisibleAt), 'The two browser events must have timestamps.');
  assert.ok(tokenArrivals.length > 1 && tokenArrivals[0] >= acceptedAt && answerVisibleAt >= tokenArrivals[0],
    'First stage token must fall between the peer accepting and the answer reaching the owner.');
  const decodeIntervalMs = tokenArrivals.at(-1) - tokenArrivals[0];
  assert.ok(decodeIntervalMs > 0);
  const latency = {
    scope: 'Single physical host; loaded stages; local WebRTC; one approved request. Includes EOS among returned IDs.',
    acceptedToFirstRank1TokenMs: Math.round(tokenArrivals[0] - acceptedAt),
    acceptedToOwnerAnswerVisibleMs: Math.round(answerVisibleAt - acceptedAt),
    rank1TokenIntervals: tokenArrivals.length - 1,
    rank1DecodeIntervalMs: Math.round(decodeIntervalMs),
    rank1TokensPerSecondAfterFirst: Math.round(1000 * (tokenArrivals.length - 1) / decodeIntervalMs * 10) / 10,
  };
  const returned = counters[1].tokens;
  const visibleIds = returned.at(-1) === 2 ? returned.slice(0, -1) : returned;
  assert.equal(createHash('sha256').update(JSON.stringify(visibleIds)).digest('hex'), serial.greedyTokenIdsSha256);
  const panel = sharedModel.locator('..');
  const screenshots = [];
  const screenshotDir = resolve(here, 'mesh-split-room');
  await mkdir(screenshotDir, { recursive: true });
  for (const width of measurementOnly ? [] : [1280, 390, 320]) {
    await pages[0].setViewportSize({ width, height: width === 1280 ? 900 : 840 });
    await panel.scrollIntoViewIfNeeded();
    const fits = await panel.evaluate(node => node.scrollWidth <= node.clientWidth + 1);
    assert.ok(fits, 'Shared model control overflowed at ' + width);
    const file = 'completed-' + width + '.png';
    await panel.screenshot({ path: resolve(screenshotDir, file), animations: 'disabled' });
    screenshots.push({ width, file: 'mesh-split-room/' + file });
  }
  await pages[0].setViewportSize({ width: 1280, height: 900 });
  if (checkWithdrawal) {
    console.log('Model answer matched the serial run. Checking withdrawal.');
    const peerSecondTab = await contexts[1].newPage();
    peerSecondTab.setDefaultTimeout(16000);
    await peerSecondTab.goto(origin + '/ui/forum.html?campus=1', { waitUntil: 'domcontentloaded' });
    const places = peerSecondTab.getByRole('button', { name: 'Places' });
    if (await places.getAttribute('aria-expanded') !== 'true') await places.click();
    await peerSecondTab.getByRole('radio', { name: 'Mesh gate' }).click();
    await button(peerSecondTab, 'Enter Agora').click();
    await peerSecondTab.getByText('Verified groups', { exact: true }).click();
    await section(peerSecondTab, 'Compute participation');
    await owner.getByLabel('Prompt to share').fill('Is the second job still authorized?');
    await button(owner, 'Send to peer').click();
    await button(peer, 'Accept and process prompt').waitFor();
    await button(peerSecondTab, 'Withdraw local compute consent').click();
    await button(peerSecondTab, 'Opt in to local compute participation').waitFor();
    await button(peer, 'Accept and process prompt').click();
    await waitFor(async () => {
      const text = await peer.innerText();
      return /withdraw|revoked|consent changed|no longer authorized|not authorized|no longer current|expired|eligibility changed|authorization changed/i.test(text)
        && !(await button(peer, 'Accept and process prompt').isVisible());
    }, 'refusal after local consent was withdrawn from another tab', 10_000);
    assert.deepEqual(counters.map(x => x.admissions), [1, 1]);
  }
  assert.deepEqual(errors, []);
  const receipt = { result: 'passed', hardware: 'one Apple Silicon Mac; two isolated Chromium profiles and two MLX processes',
    model: 'SmolLM2-135M-Instruct', revision: '422de227b90002f443a21a58b1087f6ee7632731',
    layers: [[0, 14], [15, 29]], origin: 'loopback', prompt, answer: expected, serialTokenParity: true,
    approvals: 'owner-signed membership and compute scope, two holder opt-ins, then peer accepted this job',
    admissionsBeforePeerAcceptance: 0, admissionsAfterWithdrawalInOtherTab: checkWithdrawal ? 0 : null, rank1ReceivedPrompt: false, bothCachesClosed: true, screenshots,
    latency, measuredFirstThroughLastStageHttpMs: Math.round(lastStepAt - firstStepAt), stages: counters };
  await writeFile(resolve(here, measurementOnly ? 'mesh-split-room-latency.json' : presentationOnly ? 'mesh-split-room-appearance.json' : 'mesh-split-room.json'), JSON.stringify(receipt, null, 2) + '\n');
  console.log('Verified two-stage room output:', expected);
} catch (error) {
  for (const page of visiblePages) {
    const controls = await page.locator('button:visible, summary:visible').allTextContents().catch(() => []);
    console.error('Visible controls:', controls.map(s => s.trim().slice(0, 65)).filter(Boolean).slice(-22));
    const alerts = await page.getByRole('alert').allTextContents().catch(() => []);
    console.error('Alerts:', alerts.map(s => s.trim().slice(0, 160)).slice(-3));
  }
  throw error;
} finally {
  await browser?.close();
  for (const child of processes.reverse()) {
    if (child.exitCode === null && child.signalCode === null) {
      const closed = once(child, 'exit');
      child.kill('SIGTERM');
      await Promise.race([closed, delay(1500)]);
      if (child.exitCode === null && !child.signalCode) child.kill('SIGKILL');
    }
  }
  await rm(scratch, { recursive: true, force: true });
}
