// Acceptance check: in-flight interruption while real two-holder split inference is active.
// Default scenario (`withdrawal`): places a deterministic barrier after a real rank-1 stage HTTP
// response, withdraws consent through the ordinary browser UI in a second tab, confirms no late
// visible reply, and verifies both runner caches closed.
// Optional scenario (`--scenario peer-disconnect`): closes the peer tab at the same deterministic
// barrier to trigger a real Chromium WebRTC transport interruption without sending `split-end`,
// verifies no late visible reply, terminal disconnected state, rank-0 cache release (the resource
// the surviving owner holder controls), honest rank-1 cache state, and a fresh verified handshake.
import assert from 'node:assert/strict';
import { writeFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { here, openSplitRoomFixture, waitFor } from './mesh-split-room-fixture.mjs';

function parseArgs(argv) {
  let scenario = 'withdrawal';
  let receiptPath = null;
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--help' || arg === '-h') {
      console.log([
        'Usage: node mesh-split-room-inflight-withdrawal.mjs [options]',
        '',
        'Options:',
        '  --scenario <withdrawal|peer-disconnect>  Scenario to run (default: withdrawal)',
        '  --peer-disconnect                        Alias for --scenario peer-disconnect',
        '  --receipt <path>                         Override JSON receipt output path',
        '  -h, --help                               Show this help message',
      ].join('\n'));
      process.exit(0);
    } else if (arg === '--peer-disconnect') {
      scenario = 'peer-disconnect';
    } else if (arg === '--scenario') {
      scenario = argv[++i] ?? '';
    } else if (arg.startsWith('--scenario=')) {
      scenario = arg.slice('--scenario='.length);
    } else if (arg === '--receipt') {
      receiptPath = argv[++i] ?? '';
    } else if (arg.startsWith('--receipt=')) {
      receiptPath = arg.slice('--receipt='.length);
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  if (scenario !== 'withdrawal' && scenario !== 'peer-disconnect') {
    throw new Error(`Unsupported --scenario "${scenario}". Expected "withdrawal" or "peer-disconnect".`);
  }
  if (receiptPath === '') {
    throw new Error('--receipt requires a non-empty file path.');
  }
  const defaultReceipt = scenario === 'peer-disconnect'
    ? resolve(here, 'mesh-split-room-inflight-peer-disconnect.json')
    : resolve(here, 'mesh-split-room-inflight-withdrawal.json');
  return { scenario, receiptPath: receiptPath ? resolve(receiptPath) : defaultReceipt };
}

const { scenario, receiptPath } = parseArgs(process.argv.slice(2));
const prompt = 'What is 2 + 2? Answer with one number.';
const expectedAnswer = '2 + 2 is 4.';
const settledWindowMs = 1500;

let barrierTriggered = false;
let peerInterrupted = false;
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
    if (peerInterrupted) {
      return true;
    }
    try {
      await route.fulfill({
        response,
        body,
        headers: { ...response.headers(), 'content-length': String(body.length) },
      });
    } catch (error) {
      if (!peerInterrupted) throw error;
    }
    return true;
  },
});

try {
  const { pages, owner, peer, button, counters, stageJobs, errors } = fixture;

  let peerSecondTab = null;
  if (scenario === 'withdrawal') {
    // Open the peer's second tab before accepting so withdrawal at the barrier is a single
    // ordinary browser button click, well inside LocalMeshSplitExecutor's 8 s HTTP timeout.
    peerSecondTab = await fixture.openEnrollmentTab(1);
    await button(peerSecondTab, 'Withdraw local compute consent').waitFor();
  }

  const sharedModel = owner.locator('summary').filter({ hasText: 'Shared model' });
  await sharedModel.click();
  await owner.getByLabel('Prompt to share').fill(prompt);
  await button(owner, 'Send to peer').click();
  await button(peer, 'Accept and process prompt').waitFor();
  assert.deepEqual(counters.map(x => x.admissions), [0, 0]);

  const ownerSplitSection = owner.locator('section[aria-label="Two-device split inference"]');
  await owner.evaluate((region, answer) => {
    window.sawVisibleModelResponse = false;
    const check = () => {
      const responseBox = region.querySelector('[aria-label="Model response"]');
      if (responseBox && responseBox.getClientRects().length) window.sawVisibleModelResponse = true;
      if (region.textContent?.includes(answer)) window.sawVisibleModelResponse = true;
    };
    const observer = new MutationObserver(check);
    observer.observe(region, { subtree: true, childList: true, characterData: true });
    check();
  }, expectedAnswer);

  await button(peer, 'Accept and process prompt').click();
  console.log(`Peer accepted the fresh prompt (${scenario}); waiting for deterministic barrier after real rank-1 stage response.`);

  const hit = await Promise.race([
    barrierReached,
    delay(60_000, undefined, { ref: false }).then(() => { throw new Error('Timed out waiting for real rank-1 stage response barrier.'); }),
  ]);
  assert.equal(hit.status, 200, 'Barrier must trigger after a real HTTP 200 stage response.');
  assert.ok(Number.isInteger(hit.tokenId), 'Real rank-1 stage response must carry a generated token ID.');
  assert.deepEqual(counters.map(x => x.admissions), [1, 1], 'Both stages must have admitted the in-flight job.');
  assert.ok(counters[0].steps >= 1, 'Rank 0 must have completed at least one real stage step before interruption.');
  assert.ok(counters[1].intermediatePrefill >= 1, 'Rank 1 must have completed real prefill steps before the barrier.');

  const rank0StepsAtBarrier = counters[0].steps;
  const rank1StepsBeforeFulfill = counters[1].steps;

  if (scenario === 'withdrawal') {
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
    await writeFile(receiptPath, JSON.stringify(receipt, null, 2) + '\n');
    console.log('Verified in-flight consent withdrawal: no late visible reply and both stage caches released.');
  } else {
    console.log(`Barrier hit after real rank-1 response (job ${hit.jobId}, seq ${hit.sequence}, tokenId ${hit.tokenId}). Closing peer Chromium tab to interrupt live WebRTC transport.`);

    // Abruptly close the peer's Chromium tab while rank 1 is paused at the barrier.
    // This tears down the real WebRTC DTLS/SCTP transport without running React leave() or sending split-end.
    peerInterrupted = true;
    await pages[1].close();
    releaseBarrier();

    await waitFor(async () => {
      const status = (await owner.locator('header [role="status"]').textContent().catch(() => ''))?.trim() ?? '';
      const text = await owner.innerText();
      const startAgainVisible = await button(owner, 'Start again').isVisible().catch(() => false);
      const cancelVisible = await button(owner, 'Cancel split job').isVisible().catch(() => false);
      const splitVisible = await ownerSplitSection.isVisible().catch(() => false);
      return status === 'Connection ended'
        && /direct connection closed|direct connection ended|connection ended/i.test(text)
        && startAgainVisible
        && !cancelVisible
        && !splitVisible;
    }, 'owner terminal disconnected state after peer WebRTC transport interruption', 20_000);

    const ownerDisconnectedStatus = (await owner.locator('header [role="status"]').textContent())?.trim() ?? '';

    // The surviving owner holder controls rank 0 and must explicitly close its stage cache.
    await waitFor(
      () => stageJobs[0].closed.includes(hit.jobId),
      'explicit /close on owner-controlled rank-0 stage runner after peer disconnect',
      15_000,
    );

    const [rank0Probe, rank1Probe] = await Promise.all([
      fixture.probeStageJobClosed(0, hit.jobId),
      fixture.probeStageJobClosed(1, hit.jobId),
    ]);
    assert.equal(rank0Probe.status, 400, 'Rank 0 closed-job probe must return HTTP 400.');
    assert.equal(
      rank0Probe.body?.error,
      'This job expired or was closed.',
      `Rank 0 (owner-controlled) must report the job closed (cache released), got: ${JSON.stringify(rank0Probe.body)}`,
    );
    assert.equal(rank1Probe.status, 400, 'Rank 1 closed-job probe must return HTTP 400.');
    const rank1CacheReleasedImmediately = rank1Probe.body?.error === 'This job expired or was closed.';

    // Wait a settle window to confirm no late visible reply or late stage steps occur.
    await delay(settledWindowMs);
    assert.equal(await owner.locator('[aria-label="Model response"]').count(), 0, 'No model response element may appear on the owner.');
    assert.equal(await pages[0].evaluate(() => window.sawVisibleModelResponse), false, 'No late visible reply may ever appear on the owner.');
    assert.ok(!(await owner.innerText()).includes(expectedAnswer), 'Expected answer text must never appear in the owner UI.');
    assert.equal(counters[0].steps, rank0StepsAtBarrier, 'Rank 0 must not execute any further steps after peer disconnect.');
    assert.ok(counters[1].steps <= rank1StepsBeforeFulfill + 1, 'Rank 1 must not execute any steps beyond the barrier response.');
    assert.deepEqual(counters.map(x => x.admissions), [1, 1]);

    // Verify fresh verified-room handshake from the terminal disconnected state using a new peer tab
    // in the same isolated local peer profile.
    console.log('Owner reached terminal disconnected state and released rank-0 cache. Verifying fresh handshake.');
    await button(owner, 'Start again').click();
    await button(owner, 'Invite a friend').waitFor();
    await button(owner, 'Invite a friend').click();
    const freshOffer = await owner.getByLabel('One-time host offer').inputValue();
    const freshRoomId = JSON.parse(freshOffer).roomId;
    assert.match(freshRoomId, /^[0-9a-f-]{36}$/i, 'Fresh host offer must carry a valid room UUID.');

    const peerReconnectPage = await fixture.openEnrollmentTab(1);
    const peerReconnect = peerReconnectPage.getByRole('region', { name: 'Private friend presence' });
    const peerSelect = peerReconnect.getByLabel('Peer device to verify');
    await peerSelect.waitFor();
    await peerSelect.selectOption({ index: 1 });
    await button(peerReconnect, 'Use verified peer for next room').click();
    await button(peerReconnect, 'Join with a code').click();
    await peerReconnect.getByLabel('Paste the host’s one-time offer').fill(freshOffer);
    await button(peerReconnect, 'Join friend').click();
    const freshAnswer = await peerReconnect.getByLabel('One-time answer for the host').inputValue();
    await owner.getByLabel('Paste the friend’s answer').fill(freshAnswer);
    await button(owner, 'Connect').click();
    await owner.locator('header [role="status"]').filter({ hasText: /^Verified South/ }).waitFor();
    await peerReconnect.locator('header [role="status"]').filter({ hasText: /^Verified North/ }).waitFor();

    // An abruptly closed tab cannot send /close. Verify expiry on the independently
    // running peer stage, including the period in which no browser owns the job.
    const leaseWaitStart = Date.now();
    let expiredPeer;
    do {
      expiredPeer = await fixture.probeStageJobClosed(1, hit.jobId);
      assert.equal(expiredPeer.status, 400);
      if (expiredPeer.body?.error === 'This job expired or was closed.') break;
      assert.match(expiredPeer.body?.error ?? '', /Unexpected step sequence/);
      await delay(1000);
    } while (Date.now() - leaseWaitStart < 122_000);
    assert.equal(expiredPeer.body?.error, 'This job expired or was closed.');

    // Confirm no late reply leaked even after re-establishing a fresh verified room.
    assert.equal(await owner.locator('[aria-label="Model response"]').count(), 0, 'No late model response may appear after fresh handshake.');
    assert.equal(await pages[0].evaluate(() => window.sawVisibleModelResponse), false, 'No late visible reply may ever appear on the owner.');
    assert.ok(!(await owner.innerText()).includes(expectedAnswer), 'Expected answer text must never appear in the owner UI.');
    assert.equal(counters[0].steps, rank0StepsAtBarrier, 'Rank 0 must not execute any further steps after fresh handshake.');
    assert.deepEqual(errors, []);

    const receipt = {
      result: 'passed',
      scenario: 'in-flight-peer-webrtc-disconnect',
      hardware: 'one Apple Silicon Mac; two isolated Chromium profiles and two MLX processes',
      model: 'SmolLM2-135M-Instruct',
      revision: '422de227b90002f443a21a58b1087f6ee7632731',
      layers: [[0, 14], [15, 29]],
      origin: 'loopback',
      prompt,
      interruption: 'abrupt peer Chromium tab close (real WebRTC DTLS/SCTP transport teardown without split-end)',
      barrier: {
        stage: 'rank1',
        jobId: hit.jobId,
        sequence: hit.sequence,
        httpStatus: hit.status,
        realTokenIdBeforeDisconnect: hit.tokenId,
      },
      ownerTerminalDisconnectedState: {
        verified: true,
        headerStatus: ownerDisconnectedStatus,
        startAgainVisible: true,
        splitPanelUnmounted: true,
      },
      noLateVisibleReply: true,
      settleWindowMs: settledWindowMs,
      rank1ReceivedPrompt: false,
      ownerControlledCacheReleased: true,
      rank1CacheReleasedImmediately,
      rank1CacheReleasedByLease: true,
      postHandshakeWaitForLeaseMs: Date.now() - leaseWaitStart,
      rank1CacheReleaseNote: rank1CacheReleasedImmediately
        ? 'Rank 1 reported the job closed.'
        : 'Peer tab closed abruptly before calling /close; owner cannot control peer rank-1 runner, which remains bounded by its job lease TTL.',
      closedJobProbes: [
        { rank: 0, controlledBy: 'owner (surviving holder)', status: rank0Probe.status, error: rank0Probe.body?.error ?? null },
        { rank: 1, controlledBy: 'peer (closed tab)', status: rank1Probe.status, error: rank1Probe.body?.error ?? null },
      ],
      freshHandshake: {
        supported: true,
        verified: true,
        freshRoomId,
      },
      stages: counters,
    };
    await writeFile(receiptPath, JSON.stringify(receipt, null, 2) + '\n');
    console.log('Verified in-flight peer WebRTC disconnect: no late reply, terminal disconnected state, rank-0 cache released, and fresh verified handshake completed.');
  }
} catch (error) {
  await fixture.dumpDiagnostics();
  throw error;
} finally {
  releaseBarrier();
  await fixture.cleanup();
}
