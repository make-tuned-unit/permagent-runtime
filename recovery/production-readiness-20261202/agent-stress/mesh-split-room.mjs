// Exercise both physical-stage processes and the normal room UI on one Apple Silicon Mac.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { here, openSplitRoomFixture, repo, waitFor } from './mesh-split-room-fixture.mjs';

const measurementOnly = process.argv.includes('--latency');
const presentationOnly = process.argv.includes('--presentation-only');
const checkWithdrawal = !presentationOnly && !measurementOnly;
const prompt = 'What is 2 + 2? Answer with one number.';

const outputDir = process.env.PERMAGENT_MESH_RECEIPT_DIR || here;
const fixture = await openSplitRoomFixture({ prompt });
try {
  const { pages, owner, peer, button, counters, tokenArrivals, errors, getStepSpanMs } = fixture;
  // Selectors are the labels on the shipped split panel.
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
  const screenshotDir = resolve(outputDir, 'mesh-split-room');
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
    const peerSecondTab = await fixture.openEnrollmentTab(1);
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
  const receipt = {
    result: 'passed',
    hardware: 'one Apple Silicon Mac; two isolated Chromium profiles and two MLX processes',
    model: 'SmolLM2-135M-Instruct',
    revision: '422de227b90002f443a21a58b1087f6ee7632731',
    layers: [[0, 14], [15, 29]],
    origin: 'loopback',
    prompt,
    answer: expected,
    serialTokenParity: true,
    approvals: 'owner-signed membership and compute scope, two holder opt-ins, then peer accepted this job',
    admissionsBeforePeerAcceptance: 0,
    admissionsAfterWithdrawalInOtherTab: checkWithdrawal ? 0 : null,
    rank1ReceivedPrompt: false,
    bothCachesClosed: true,
    screenshots,
    latency,
    measuredFirstThroughLastStageHttpMs: getStepSpanMs(),
    stages: counters,
  };
  await writeFile(resolve(outputDir, measurementOnly ? 'mesh-split-room-latency.json' : presentationOnly ? 'mesh-split-room-appearance.json' : 'mesh-split-room.json'), JSON.stringify(receipt, null, 2) + '\n');
  console.log('Verified two-stage room output:', expected);
} catch (error) {
  await fixture.dumpDiagnostics();
  throw error;
} finally {
  await fixture.cleanup();
}
