// Acceptance check: holder withdraws local compute consent while real two-holder split inference is in flight.
// Places a deterministic barrier after a real rank-1 stage HTTP response, withdraws consent through the
// ordinary browser UI in a second tab, confirms no late visible reply, and verifies both runner caches closed.
import assert from 'node:assert/strict';
import { writeFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { here, openSplitRoomFixture, waitFor } from './mesh-split-room-fixture.mjs';

const prompt = 'What is 2 + 2? Answer with one number.';
const expectedAnswer = '2 + 2 is 4.';
const settledWindowMs = 1500;

let barrierTriggered = false;
let resolveBarrierReached;
const barrierReached = new Promise(resolvePromise => { resolveBarrierReached = resolvePromise; });
let releaseBarrier = () => {};
const barrierRelease = new Promise(resolvePromise => { releaseBarrier = resolvePromise; });

const fixture = await openSplitRoomFixture({
  prompt,
  async onStageRoute({ index, url, route }) {
    const stepMatch = /^\/jobs\/([a-f0-9-]{36})\/step$/.exec(url.pathname);
    if (index !== 1 || route.request().method() !== 'POST' || !stepMatch || barrierTriggered) {
      return false;
    }
    const outgoing = route.request().postDataJSON();
    if (outgoing?.returnToken !== true) return false;
    barrierTriggered = true;
    const response = await route.fetch();
    const body = await response.body();
    let parsed = null;
    try { parsed = JSON.parse(body.toString('utf8')); } catch { parsed = null; }
    resolveBarrierReached({
      jobId: stepMatch[1],
      sequence: outgoing.sequence,
      status: response.status(),
      tokenId: parsed?.tokenId,
    });
    await barrierRelease;
    await route.fulfill({
      response,
      body,
      headers: { ...response.headers(), 'content-length': String(body.length) },
    });
    return true;
  },
});

try {
  const { pages, owner, peer, button, counters, stageJobs, errors } = fixture;

  // Open the peer's second tab before accepting so withdrawal at the barrier is a single
  // ordinary browser button click, well inside LocalMeshSplitExecutor's 8 s HTTP timeout.
  const peerSecondTab = await fixture.openEnrollmentTab(1);
  await button(peerSecondTab, 'Withdraw local compute consent').waitFor();

  const sharedModel = owner.locator('summary').filter({ hasText: 'Shared model' });
  await sharedModel.click();
  await owner.getByLabel('Prompt to share').fill(prompt);
  await button(owner, 'Send to peer').click();
  await button(peer, 'Accept and process prompt').waitFor();
  assert.deepEqual(counters.map(x => x.admissions), [0, 0]);

  const ownerSplitSection = owner.locator('section[aria-label="Two-device split inference"]');
  await ownerSplitSection.evaluate((section, answer) => {
    window.sawVisibleModelResponse = false;
    const check = () => {
      const responseBox = section.querySelector('[aria-label="Model response"]');
      if (responseBox && responseBox.getClientRects().length) window.sawVisibleModelResponse = true;
      if (section.textContent?.includes(answer)) window.sawVisibleModelResponse = true;
    };
    const observer = new MutationObserver(check);
    observer.observe(section, { subtree: true, childList: true, characterData: true });
    check();
  }, expectedAnswer);

  await button(peer, 'Accept and process prompt').click();
  console.log('Peer accepted the fresh prompt; waiting for deterministic barrier after real rank-1 stage response.');

  const hit = await Promise.race([
    barrierReached,
    delay(60_000, undefined, { ref: false }).then(() => { throw new Error('Timed out waiting for real rank-1 stage response barrier.'); }),
  ]);
  assert.equal(hit.status, 200, 'Barrier must trigger after a real HTTP 200 stage response.');
  assert.ok(Number.isInteger(hit.tokenId), 'Real rank-1 stage response must carry a generated token ID.');
  assert.deepEqual(counters.map(x => x.admissions), [1, 1], 'Both stages must have admitted the in-flight job.');
  assert.ok(counters[0].steps >= 1, 'Rank 0 must have completed at least one real stage step before withdrawal.');
  assert.ok(counters[1].intermediatePrefill >= 1, 'Rank 1 must have completed real prefill steps before the barrier.');

  const rank0StepsAtBarrier = counters[0].steps;
  const rank1StepsBeforeFulfill = counters[1].steps;
  console.log(`Barrier hit after real rank-1 response (job ${hit.jobId}, seq ${hit.sequence}, tokenId ${hit.tokenId}). Withdrawing consent in peer second tab.`);

  // Ordinary browser consent withdrawal in the peer's second tab while inference is paused at the barrier.
  await button(peerSecondTab, 'Withdraw local compute consent').click();
  await button(peerSecondTab, 'Opt in to local compute participation').waitFor();
  releaseBarrier();

  await waitFor(async () => {
    const text = await peer.innerText();
    const runningButtonVisible = await button(peer, 'Cancel split job').isVisible().catch(() => false);
    return /changed in another tab|withdraw|revoked|stopped/i.test(text) && !runningButtonVisible;
  }, 'peer cancellation after in-flight consent withdrawal', 15_000);

  await waitFor(async () => {
    const text = await owner.innerText();
    const runningButtonVisible = await button(owner, 'Cancel split job').isVisible().catch(() => false);
    return /peer ended the split job \(rejected\)|stopped|cancelled|rejected/i.test(text) && !runningButtonVisible;
  }, 'owner cancellation notification after peer withdrew consent', 15_000);

  await waitFor(
    () => stageJobs[0].closed.includes(hit.jobId) && stageJobs[1].closed.includes(hit.jobId),
    'explicit /close on both stage runners for the withdrawn job',
    15_000,
  );

  // Verify job cache release directly against both real MLX stage processes.
  // A live job has already advanced past sequence 0. The probe distinguishes a cleared
  // job from a live job rejecting an out-of-order step.
  const cacheProbes = await Promise.all([
    fixture.probeStageJobClosed(0, hit.jobId),
    fixture.probeStageJobClosed(1, hit.jobId),
  ]);
  for (const [rank, probe] of cacheProbes.entries()) {
    assert.equal(probe.status, 400, `Rank ${rank} closed-job probe must return HTTP 400.`);
    assert.equal(
      probe.body?.error,
      'This job expired or was closed.',
      `Rank ${rank} must report the job closed (cache released), got: ${JSON.stringify(probe.body)}`,
    );
  }

  // Wait a settle window to confirm no late visible reply or late stage steps occur.
  await delay(settledWindowMs);
  assert.equal(await owner.locator('[aria-label="Model response"]').count(), 0, 'No model response element may appear on the owner.');
  assert.equal(await pages[0].evaluate(() => window.sawVisibleModelResponse), false, 'No late visible reply may ever appear on the owner.');
  assert.ok(!(await ownerSplitSection.innerText()).includes(expectedAnswer), 'Expected answer text must never appear in the owner UI.');
  assert.equal(counters[0].steps, rank0StepsAtBarrier, 'Rank 0 must not execute any further steps after withdrawal.');
  assert.equal(counters[1].steps, rank1StepsBeforeFulfill + 1, 'Rank 1 must not execute any steps beyond the barrier response.');
  assert.equal(counters[1].tokens.length, 1, 'Only the single pre-withdrawal barrier token may have been produced on rank 1.');
  assert.deepEqual(counters.map(x => x.admissions), [1, 1]);
  assert.deepEqual(errors, []);

  const receipt = {
    result: 'passed',
    scenario: 'in-flight-compute-consent-withdrawal',
    hardware: 'one Apple Silicon Mac; two isolated Chromium profiles and two MLX processes',
    model: 'SmolLM2-135M-Instruct',
    revision: '422de227b90002f443a21a58b1087f6ee7632731',
    layers: [[0, 14], [15, 29]],
    origin: 'loopback',
    prompt,
    withdrawingHolder: 'peer (rank1) via ordinary browser Compute participation button in second tab',
    barrier: {
      stage: 'rank1',
      jobId: hit.jobId,
      sequence: hit.sequence,
      httpStatus: hit.status,
      realTokenIdBeforeWithdrawal: hit.tokenId,
    },
    noLateVisibleReply: true,
    settleWindowMs: settledWindowMs,
    rank1ReceivedPrompt: false,
    bothCachesClosed: true,
    closedJobProbes: cacheProbes.map((probe, rank) => ({
      rank,
      status: probe.status,
      error: probe.body?.error ?? null,
    })),
    stages: counters,
  };
  await writeFile(
    resolve(here, 'mesh-split-room-inflight-withdrawal.json'),
    JSON.stringify(receipt, null, 2) + '\n',
  );
  console.log('Verified in-flight consent withdrawal: no late visible reply and both stage caches released.');
} catch (error) {
  await fixture.dumpDiagnostics();
  throw error;
} finally {
  releaseBarrier();
  await fixture.cleanup();
}
