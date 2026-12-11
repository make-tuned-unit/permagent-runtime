// Shared two-profile Chromium + two-MLX-stage fixture for verified-group split room checks.
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { createRequire } from 'node:module';
import { createServer } from 'node:net';
import { mkdtemp, rm } from 'node:fs/promises';
import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { setTimeout as delay } from 'node:timers/promises';

export const here = dirname(fileURLToPath(import.meta.url));
export const repo = resolve(here, '../../..');
const ui = resolve(repo, 'ui/command-center');

export async function waitFor(fn, label, timeout = 60_000) {
  const end = Date.now() + timeout;
  do {
    const result = await fn();
    if (result) return result;
    await delay(120);
  } while (Date.now() < end);
  throw new Error('Timed out waiting for ' + label);
}

export async function openSplitRoomFixture({ prompt, onStageRoute } = {}) {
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
  const visiblePages = [];
  const tokenArrivals = [];
  const counters = [0, 1].map(() => ({
    admissions: 0,
    steps: 0,
    intermediatePrefill: 0,
    tokens: [],
    explicitlyClosed: 0,
  }));
  const stageJobs = [0, 1].map(() => ({ closed: [] }));
  let firstStepAt;
  let lastStepAt;
  const errors = [];

  function launch(cmd, args, options = {}) {
    const child = spawn(cmd, args, { stdio: ['ignore', 'pipe', 'pipe'], ...options });
    processes.push(child);
    return child;
  }

  async function startStage(i) {
    const child = launch(resolve(runtime, 'venv/bin/python'), [
      resolve(repo, 'scripts/mesh-stage/runner.py'),
      '--role', 'rank' + i,
      '--model-dir', resolve(runtime, 'model'),
      '--app-origin', origin,
    ]);
    let output = '';
    let err = '';
    child.stdout.on('data', chunk => { output += chunk.toString(); });
    child.stderr.on('data', chunk => { err = (err + chunk.toString()).slice(-1800); });
    return await waitFor(() => {
      if (child.exitCode !== null) throw new Error('Local MLX stage exited: ' + err);
      return output.match(/Connection code  (rank[01]\.[A-Za-z0-9_-]{43})/)?.[1];
    }, 'loaded model stage ' + i, 90_000);
  }

  const button = (el, name) => el.getByRole('button', { name, exact: true });
  const section = (el, label) => el.locator('summary').filter({ hasText: new RegExp('^' + label + '$') }).click();

  async function dumpDiagnostics() {
    for (const page of visiblePages) {
      const controls = await page.locator('button:visible, summary:visible').allTextContents().catch(() => []);
      console.error('Visible controls:', controls.map(s => s.trim().slice(0, 65)).filter(Boolean).slice(-22));
      const alerts = await page.getByRole('alert').allTextContents().catch(() => []);
      console.error('Alerts:', alerts.map(s => s.trim().slice(0, 160)).slice(-3));
    }
  }

  async function cleanup() {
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

  try {
    const stages = await Promise.all([startStage(0), startStage(1)]);
    console.log('Both pinned model stages loaded.');
    const vite = launch(process.execPath, [
      resolve(ui, 'node_modules/vite/bin/vite.js'),
      '--host', '127.0.0.1', '--port', String(port), '--strictPort',
    ], {
      cwd: ui,
      env: { ...process.env, PERMAGENT_UI_CACHE_DIR: resolve(scratch, 'vite-cache') },
    });
    vite.stdout.resume();
    vite.stderr.resume();
    await waitFor(async () => {
      if (vite.exitCode !== null) throw new Error('Local UI server exited.');
      return fetch(origin + '/ui/forum.html').then(r => r.ok).catch(() => false);
    }, 'Solar Forum');
    browser = await chromium.launch({
      executablePath: chrome,
      headless: true,
      args: [
        '--disable-background-networking',
        '--disable-component-update',
        '--disable-sync',
        '--allow-loopback-in-peer-connection',
      ],
    });
    const contexts = [await browser.newContext(), await browser.newContext()];
    const pages = await Promise.all(contexts.map(async (context, i) => {
      const sPort = String(39841 + i);
      await context.route('**/*', async route => {
        const u = new URL(route.request().url());
        const source = u.origin === origin && /^\/ui\/|^\/@|^\/node_modules\//.test(u.pathname);
        const stage = u.protocol === 'http:' && u.hostname === '127.0.0.1' && u.port === sPort;
        if (stage && onStageRoute) {
          const handled = await onStageRoute({ index: i, port: sPort, url: u, route });
          if (handled) return;
        }
        return source || stage || ['blob:', 'data:'].includes(u.protocol)
          ? route.continue()
          : route.abort('blockedbyclient');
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
          if (i === 1 && ((prompt && JSON.stringify(outgoing).includes(prompt)) || 'prompt' in outgoing)) {
            throw new Error('Raw prompt reached rank 1.');
          }
          if (u.pathname === '/jobs') counters[i].admissions++;
          const closeMatch = /^\/jobs\/([a-f0-9-]{36})\/close$/.exec(u.pathname);
          if (closeMatch) {
            counters[i].explicitlyClosed++;
            stageJobs[i].closed.push(closeMatch[1]);
          }
          if (u.pathname.endsWith('/step')) {
            const observedAt = performance.timeOrigin + performance.now();
            firstStepAt ??= performance.now();
            lastStepAt = performance.now();
            counters[i].steps++;
            if (i !== 1) return;
            const data = await response.json();
            if (!outgoing.returnToken) counters[1].intermediatePrefill++;
            if (Number.isInteger(data.tokenId)) {
              counters[1].tokens.push(data.tokenId);
              tokenArrivals.push(observedAt);
            }
          }
        } catch (err) {
          errors.push(err.message);
        }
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
    console.log('Both peer devices verified.');

    async function openEnrollmentTab(contextIndex) {
      const tab = await contexts[contextIndex].newPage();
      visiblePages.push(tab);
      tab.setDefaultTimeout(16000);
      tab.on('pageerror', err => errors.push(err.message));
      await tab.goto(origin + '/ui/forum.html?campus=1', { waitUntil: 'domcontentloaded' });
      const places = tab.getByRole('button', { name: 'Places' });
      if (await places.getAttribute('aria-expanded') !== 'true') await places.click();
      await tab.getByRole('radio', { name: 'Mesh gate' }).click();
      await button(tab, 'Enter Agora').click();
      await tab.getByText('Verified groups', { exact: true }).click();
      await section(tab, 'Compute participation');
      return tab;
    }

    async function probeStageJobClosed(index, jobId) {
      const secret = stages[index].split('.')[1];
      const response = await fetch(`http://127.0.0.1:${39841 + index}/jobs/${jobId}/step`, {
        method: 'POST',
        headers: {
          Origin: origin,
          Authorization: 'Bearer ' + secret,
          'Content-Type': 'application/json',
        },
        body: JSON.stringify({ sequence: 0 }),
      });
      const body = await response.json();
      return { status: response.status, body };
    }

    return {
      pages,
      owner,
      peer,
      button,
      counters,
      stageJobs,
      tokenArrivals,
      errors,
      getStepSpanMs: () => Math.round(lastStepAt - firstStepAt),
      openEnrollmentTab,
      probeStageJobClosed,
      dumpDiagnostics,
      cleanup,
    };
  } catch (error) {
    await dumpDiagnostics();
    await cleanup();
    throw error;
  }
}
