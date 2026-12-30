/**
 * Decision Inbox — real-client wire-contract tests (Lane L4).
 *
 * Pins the client to L1's ACTUAL wire format with a stubbed fetch:
 * envelope flattening, camelCase answer body, Bearer auth, 409 mapping,
 * history cursor, and the card-sourced L2 evidence digest path.
 * Fixture shapes mirror routes/decisions.rs + verification/digest.rs.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('../../../lib/api', () => ({
  getApiBaseUrl: () => 'http://daemon.test',
  loadDaemonToken: async () => 'tok-123',
}));

import { realDecisionsClient } from './client';
import { CONFLICT_REASON_MAX, DecisionConflictError, approveStartsReview, choiceOptions, conflictReasonFrom, deadLetterText, draftText, recommendedChoiceId, resolutionText } from './types';
import type { Decision, HistoryItem } from './types';

const wireDecision = {
  id: 'd-1',
  kind: 'approve_review',
  goal_id: 'g-1',
  project_id: 'p-1',
  tier: 2,
  headline: 'Ship the change: decision queue saving',
  detail: 'Worker reported success; goal moved to Review.',
  payload: {},
  rank: 0.9,
  status: 'open',
  answer: null,
  answer_note: null,
  answer_choice_id: null,
  answer_input: null,
  acted_by: null,
  created_at: '2026-06-12T00:00:00Z',
  resolved_at: null,
  goal_title: 'Decision queue saving',
};

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

let fetchMock: ReturnType<typeof vi.fn>;

beforeEach(() => {
  fetchMock = vi.fn();
  vi.stubGlobal('fetch', fetchMock);
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('realDecisionsClient.list', () => {
  it('flattens the {items, summary} envelope and sends the Bearer token', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse({
      items: [wireDecision],
      summary: {
        total_pending: 13,
        handled_count: 7,
        goals_in_flight: 6,
        oldest_pending_at: '2026-06-11T20:00:00Z',
      },
    }));

    const res = await realDecisionsClient.list();

    expect(fetchMock).toHaveBeenCalledTimes(1);
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe('http://daemon.test/api/decisions');
    expect((init.headers as Record<string, string>).Authorization).toBe('Bearer tok-123');

    expect(res.decisions).toHaveLength(1);
    expect(res.decisions[0].headline).toBe('Ship the change: decision queue saving');
    expect(res.decisions[0].goal_title).toBe('Decision queue saving');
    expect(res.total_pending).toBe(13);
    expect(res.handled_count).toBe(7);
    expect(res.goals_in_flight).toBe(6);
    expect(res.oldest_pending_at).toBe('2026-06-11T20:00:00Z');
  });

  it('passes ?all=1 for the overflow expansion', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse({
      items: [],
      summary: { total_pending: 0, handled_count: 0, goals_in_flight: 0, oldest_pending_at: null },
    }));
    await realDecisionsClient.list({ all: true });
    expect(fetchMock.mock.calls[0][0]).toBe('http://daemon.test/api/decisions?all=1');
  });
});

describe('realDecisionsClient.answer', () => {
  it('sends the camelCase wire body (choiceId/inputText) and unwraps the envelope', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse({
      decision: { ...wireDecision, status: 'answered', answer: 'choice', answer_choice_id: 'opt-a' },
      effect: null,
      effectError: null,
    }));

    const res = await realDecisionsClient.answer('d-1', {
      answer: 'choice',
      choice_id: 'opt-a',
      input_text: 'free text',
      note: 'a note',
    });

    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe('http://daemon.test/api/decisions/d-1/answer');
    expect(init.method).toBe('POST');
    const body = JSON.parse(init.body as string);
    // AnswerRequest is rename_all = camelCase (routes/decisions.rs:53-60).
    expect(body).toEqual({ answer: 'choice', note: 'a note', choiceId: 'opt-a', inputText: 'free text' });
    expect(body.choice_id).toBeUndefined();
    expect(body.input_text).toBeUndefined();

    expect(res.kind).toBe('answered');
    if (res.kind !== 'answered') return;
    expect(res.decision.answer).toBe('choice');
    expect(res.effect).toBeNull();
    expect(res.effect_error).toBeNull();
  });

  it('sends the agreement to end the goal as endGoal, and only when it was given', async () => {
    const answered = () => jsonResponse({
      decision: { ...wireDecision, status: 'answered', answer: 'reject' }, effect: null, effectError: null,
    });
    fetchMock.mockResolvedValueOnce(answered()).mockResolvedValueOnce(answered());
    await realDecisionsClient.answer('d-1', { answer: 'reject', end_goal: true });
    await realDecisionsClient.answer('d-1', { answer: 'reject', note: 'Missing tests' });
    const sent = fetchMock.mock.calls.map(([, init]) => JSON.parse(init.body as string));
    expect(sent).toEqual([{ answer: 'reject', endGoal: true }, { answer: 'reject', note: 'Missing tests' }]);
  });

  it('sends approve-with-edits as answer=edit + inputText to the mounted endpoint', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse({
      decision: {
        ...wireDecision, kind: 'automation_proposal',
        status: 'answered', answer: 'edit', answer_input: 'git status && git pull --rebase',
      },
      effect: 'automation proposal approved with edits',
      effectError: null,
    }));

    const res = await realDecisionsClient.answer('d-1', {
      answer: 'edit',
      input_text: 'git status && git pull --rebase',
    });

    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe('http://daemon.test/api/decisions/d-1/answer');
    expect(init.method).toBe('POST');
    const body = JSON.parse(init.body as string);
    // The revised draft rides in inputText (AnswerRequest camelCase); the daemon
    // stores answer='edit' and learns the correction.
    expect(body).toEqual({ answer: 'edit', inputText: 'git status && git pull --rebase' });
    if (res.kind !== 'answered') throw new Error('expected a 200 answer');
    expect(res.decision.answer).toBe('edit');
    expect(res.effect).toBe('automation proposal approved with edits');
  });

  it('surfaces the gated effect and maps effectError → effect_error', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse({
      decision: { ...wireDecision, status: 'answered', answer: 'approve' },
      effect: 'goal approved: Review → Complete',
      effectError: 'dependents promotion failed',
    }));
    const res = await realDecisionsClient.answer('d-1', { answer: 'approve' });
    if (res.kind !== 'answered') throw new Error('expected a 200 answer');
    expect(res.effect).toBe('goal approved: Review → Complete');
    expect(res.effect_error).toBe('dependents promotion failed');
  });

  it('maps HTTP 409 to DecisionConflictError', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse('Decision already resolved (status: answered)', 409));
    await expect(realDecisionsClient.answer('d-1', { answer: 'approve' }))
      .rejects.toBeInstanceOf(DecisionConflictError);
  });

  // C8: the daemon's 409 body is its reason (text/plain from
  // `(StatusCode::CONFLICT, String)`); the error carries it for the card.
  it("carries a 409's plain-text reason on the error", async () => {
    fetchMock.mockResolvedValueOnce(new Response('This goal needs an independent review before it can land.', {
      status: 409, headers: { 'Content-Type': 'text/plain; charset=utf-8' },
    }));
    const error = await realDecisionsClient.answer('d-1', { answer: 'approve' }).catch(e => e);
    expect(error).toBeInstanceOf(DecisionConflictError);
    expect(error.reason).toBe('This goal needs an independent review before it can land.');
  });

  it('a 409 with an empty body carries no reason', async () => {
    fetchMock.mockResolvedValueOnce(new Response('', { status: 409 }));
    const error = await realDecisionsClient.answer('d-1', { answer: 'approve' }).catch(e => e);
    expect(error).toBeInstanceOf(DecisionConflictError);
    expect(error.reason).toBeNull();
  });

  // A hold flushed on pagehide: the request must be `keepalive` (so it
  // outlives the page) and be ISSUED inside the handler, not in a later
  // continuation the closing page may never run.
  it('a keepalive answer is sent as keepalive, synchronously, with the Bearer token', async () => {
    fetchMock.mockImplementation(async () => jsonResponse({ decision: { ...wireDecision, status: 'answered' }, effect: null, effectError: null }));
    await realDecisionsClient.answer('d-0', { answer: 'approve' });
    fetchMock.mockClear();
    const pending = realDecisionsClient.answer('d-1', { answer: 'approve' }, { keepalive: true });
    expect(fetchMock).toHaveBeenCalledTimes(1);
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe('http://daemon.test/api/decisions/d-1/answer');
    expect(init.keepalive).toBe(true);
    expect((init.headers as Record<string, string>).Authorization).toBe('Bearer tok-123');
    await pending;
    await realDecisionsClient.answer('d-2', { answer: 'approve' });
    expect(fetchMock.mock.calls[1][1].keepalive).toBeUndefined();
  });
});

describe('realDecisionsClient.history', () => {
  it('maps {items, nextBefore} with the audit join', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse({
      items: [{
        ...wireDecision,
        status: 'answered',
        answer: 'approve',
        acted_by: 'henry-policy',
        resolved_at: '2026-06-12T01:00:00Z',
        seq: 41,
        outcome: 'approve',
        audit_acted_by: 'henry-policy',
        audit_created_at: '2026-06-12T01:00:00Z',
      }],
      nextBefore: 41,
    }));
    const res = await realDecisionsClient.history();
    expect(res.items[0].seq).toBe(41);
    expect(res.items[0].audit_acted_by).toBe('henry-policy');
    expect(res.next_before).toBe(41);
  });
});

describe('realDecisionsClient.evidence', () => {
  it('reads the CANONICAL record — dispatch_evidence.verdict.evidence_digest wins over a contradictory legacy verification key (#458)', async () => {
    // Minimal digests passing the client's shape check. The legacy key carries
    // the old root_path-computed record; the canonical one is worktree-true.
    const canonical = {
      checks_summary: { passed_count: 4, total_count: 4, one_line: 'All 4 checks passed' },
      verifier_summary: 'worktree-correct verdict',
    };
    const legacy = {
      checks_summary: { passed_count: 0, total_count: 4, one_line: 'checks failed (stale root_path)' },
      verifier_summary: 'stale root_path verdict',
    };
    fetchMock.mockResolvedValueOnce(jsonResponse({
      id: 'g-1', projectId: 'p-1',
      metadataJson: {
        dispatch_evidence: { verdict: { evidence_digest: canonical } },
        verification: { evidence_digest: legacy },
      },
    }));
    const res = await realDecisionsClient.evidence('p-1', 'g-1');
    expect(res?.verifier_summary).toBe('worktree-correct verdict');
    expect(res?.checks_summary.one_line).toBe('All 4 checks passed');
  });

  it('falls back to legacy metadataJson.verification.evidence_digest for pre-consolidation goals', async () => {
    const digest = {
      version: 1,
      goal_id: 'g-1',
      goal_title: 'Decision queue saving',
      checks_summary: { passed_count: 4, total_count: 4, tests_run: 412, one_line: 'All 4 automated checks passed (412 tests)' },
      verifier_summary: "Henry's reviewer confirmed the work matches what was approved",
      costs: { cost_usd: 4.02, accumulated_total_tokens: 1900000, worker_session_id: 's-1', attempt_count: 1, note: null },
      checks: [],
      diff: { files_changed: 14, insertions: 482, deletions: 97, per_file: [] },
      out_of_path_files: [],
      verifier: { status: 'pass', rationale: 'Looks right.', model: 'localmodel:7b', degraded_reason: null },
      started_at: 't0',
      finished_at: 't1',
    };
    // CardResponse is camelCase (routes/cards.rs:57-73) → metadataJson.
    fetchMock.mockResolvedValueOnce(jsonResponse({
      id: 'g-1', projectId: 'p-1', metadataJson: { verification: { evidence_digest: digest } },
    }));
    const res = await realDecisionsClient.evidence('p-1', 'g-1');
    expect(fetchMock.mock.calls[0][0]).toBe('http://daemon.test/api/projects/p-1/cards/g-1');
    expect(res?.checks_summary.one_line).toBe('All 4 automated checks passed (412 tests)');
    expect(res?.costs.cost_usd).toBe(4.02);
  });

  it('returns null when no verification has been recorded', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse({ id: 'g-1', projectId: 'p-1', metadataJson: {} }));
    expect(await realDecisionsClient.evidence('p-1', 'g-1')).toBeNull();
  });

  it('returns null on fetch failure (missing card)', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse({ message: 'not found' }, 404));
    expect(await realDecisionsClient.evidence('p-1', 'g-1')).toBeNull();
  });
});

describe('realDecisionsClient.dispatchEvidence', () => {
  const dispatchEv = {
    worktree_path: '/tmp/wt/goal-1',
    baseline_commit: 'abc1234',
    head_commit: 'def5678',
    commits: ['def5678 fix: the thing'],
    diffstat: ' 2 files changed, 10 insertions(+), 3 deletions(-)',
    files_changed: 2,
    insertions: 10,
    deletions: 3,
    push_target: 'origin/main',
    worker_summary: 'Did the thing.',
  };

  it('reads metadataJson.dispatch_evidence including push_target (informed-reject source, #458)', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse({
      id: 'g-1', projectId: 'p-1', metadataJson: { dispatch_evidence: dispatchEv },
    }));
    const res = await realDecisionsClient.dispatchEvidence('p-1', 'g-1');
    expect(fetchMock.mock.calls[0][0]).toBe('http://daemon.test/api/projects/p-1/cards/g-1');
    expect(res?.push_target).toBe('origin/main');
    expect(res?.commits).toEqual(['def5678 fix: the thing']);
  });

  it('returns null when no dispatch evidence exists or the shape is wrong', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse({ id: 'g-1', projectId: 'p-1', metadataJson: {} }));
    expect(await realDecisionsClient.dispatchEvidence('p-1', 'g-1')).toBeNull();
    fetchMock.mockResolvedValueOnce(jsonResponse({
      id: 'g-1', projectId: 'p-1', metadataJson: { dispatch_evidence: { commits: 'not-an-array' } },
    }));
    expect(await realDecisionsClient.dispatchEvidence('p-1', 'g-1')).toBeNull();
  });
});

describe('payload helpers', () => {
  const choice: Decision = {
    ...wireDecision,
    kind: 'choice',
    payload: {
      question: 'Pick one',
      options: [{ id: 'a', label: 'Option A' }, { id: 'b', label: 'Option B' }],
      default: 'a',
    },
  };

  it('choiceOptions reads payload.options for choice decisions only', () => {
    expect(choiceOptions(choice).map(o => o.id)).toEqual(['a', 'b']);
    expect(choiceOptions({ ...wireDecision } as Decision)).toEqual([]);
  });

  it('recommendedChoiceId reads payload.default', () => {
    expect(recommendedChoiceId(choice)).toBe('a');
    expect(recommendedChoiceId({ ...choice, payload: { question: 'q', options: [] } })).toBeNull();
  });

  it('resolutionText maps the answer enum without inventing content', () => {
    expect(resolutionText({ ...wireDecision, answer: 'approve', acted_by: 'henry-policy' } as Decision))
      .toBe('Approved by your agent');
    expect(resolutionText({ ...wireDecision, answer: 'reject', acted_by: 'owner', answer_note: 'not yet' } as Decision))
      .toBe('Rejected — note: not yet');
    expect(resolutionText({ ...wireDecision, answer: 'edit', acted_by: 'owner' } as Decision))
      .toBe('Accepted with edits');
  });

  it('deadLetterText only fires on the dead-letter audit row (CASE A fix #4)', () => {
    const historyRow = (outcome: string): HistoryItem => ({
      ...wireDecision,
      status: 'answered',
      answer: 'approve',
      acted_by: 'owner',
      seq: 1,
      outcome,
      audit_acted_by: 'owner',
      audit_created_at: '2026-06-12T00:05:00Z',
    } as HistoryItem);

    // Ordinary rows (the answer itself, a plain success outcome): no line.
    expect(deadLetterText(historyRow('approve'))).toBeNull();
    expect(deadLetterText(historyRow('effect_retry: NotFound'))).toBeNull();

    // The dead-letter row: a plain-language line naming the real error, never
    // silently indistinguishable from a decision whose effect actually ran.
    expect(deadLetterText(historyRow('effect_dead: NotFound'))).toBe(
      'Approved, but this never took effect after every retry — NotFound',
    );
    // The Rust side always writes "effect_dead: " (with the separator space)
    // even when the underlying error string is empty.
    expect(deadLetterText(historyRow('effect_dead: '))).toBe(
      'Approved, but this never took effect after every retry.',
    );
  });

  it('draftText reads payload.draft only when it is a non-empty string', () => {
    const withDraft: Decision = {
      ...wireDecision, kind: 'automation_proposal',
      payload: { normalized_command: 'ls', draft: 'ls -la' },
    };
    expect(draftText(withDraft)).toBe('ls -la');
    // Absent, empty, or non-string drafts read as null (no edit affordance).
    expect(draftText({ ...wireDecision } as Decision)).toBeNull();
    expect(draftText({ ...withDraft, payload: { draft: '   ' } } as Decision)).toBeNull();
    expect(draftText({ ...withDraft, payload: { draft: 42 } } as Decision)).toBeNull();
  });
});

describe('conflictReasonFrom (C8)', () => {
  it('keeps plain text, collapsing whitespace and control characters', () => {
    expect(conflictReasonFrom('  Needs review.\n\tThen land. \u0007')).toBe('Needs review. Then land.');
  });
  it('reads message/error/reason from a JSON body', () => {
    expect(conflictReasonFrom(JSON.stringify({ message: 'Already answered.' }))).toBe('Already answered.');
    expect(conflictReasonFrom(JSON.stringify({ error: 'Gate not cleared.' }))).toBe('Gate not cleared.');
    expect(conflictReasonFrom(JSON.stringify({ code: 7 }))).toBeNull();
  });
  it('refuses markup and nothing', () => {
    expect(conflictReasonFrom('<html><body>502 Bad Gateway</body></html>')).toBeNull();
    expect(conflictReasonFrom('<b>bold</b> claim')).toBeNull();
    expect(conflictReasonFrom('')).toBeNull();
    expect(conflictReasonFrom('   ')).toBeNull();
    expect(conflictReasonFrom(null)).toBeNull();
  });
  it('bounds the length', () => {
    const out = conflictReasonFrom('x'.repeat(1000))!;
    expect(out.length).toBe(CONFLICT_REASON_MAX);
    expect(out.endsWith('…')).toBe(true);
  });
  it('drops bidi override/isolate controls', () => {
    expect(conflictReasonFrom('Needs \u202Eweiver\u202C review \u2066x\u2069.')).toBe('Needs weiver review x.');
  });
  it('cuts on a grapheme boundary, never inside an emoji', () => {
    const family = '👨‍👩‍👧';
    const out = conflictReasonFrom(family.repeat(400))!;
    expect(out.endsWith('…')).toBe(true);
    expect(out.slice(0, -1)).toBe(family.repeat(CONFLICT_REASON_MAX - 1));
  });
});

// ── Approve-then-review: the answer's status decides what happened ─────────

const wireReview = {
  jobId: 'job-1', decisionId: 'd-1', goalId: 'g-1', state: 'running', outcome: null, reason: null, findings: [],
  candidateHead: 'abc', trunkHead: 'def', createdAt: '2026-06-12T00:00:00Z', startedAt: '2026-06-12T00:00:01Z',
  finishedAt: null, elapsedSecs: 12, timeLimitSecs: 600, currentReviewer: 'acme/reviewer-1', spentUsd: 0.02,
  heldUsd: 0.1, commitSpentUsd: 0.02, reviewsOfThisCommit: 1, maxReviewsPerCommit: 3, canReviewAgain: false,
  cancelNote: 'Spend already made is not refunded.',
};

describe('realDecisionsClient.answer: 200 / 202 / 422 / 409', () => {
  it('200 is an answered decision, as before', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse({ decision: { ...wireDecision, status: 'answered' }, effect: 'landed', effectError: null }));
    const res = await realDecisionsClient.answer('d-1', { answer: 'approve' });
    expect(res).toMatchObject({ kind: 'answered', effect: 'landed', effect_error: null });
  });

  it('202 is a review in progress: the decision stays open and carries the review', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse({ decision: wireDecision, effect: null, effectError: null, review: wireReview }, 202));
    const res = await realDecisionsClient.answer('d-1', { answer: 'approve' });
    expect(res.kind).toBe('review');
    if (res.kind !== 'review') return;
    expect(res.decision?.status).toBe('open');
    expect(res.review?.jobId).toBe('job-1');
    expect(res.review?.state).toBe('running');
  });

  it('422 is a refusal with its reason; the decision is still open', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse({ decision: wireDecision, effect: null, effectError: null, refused: true, reason: 'Verification is not ready.' }, 422));
    const res = await realDecisionsClient.answer('d-1', { answer: 'approve' });
    expect(res).toMatchObject({ kind: 'refused', reason: 'Verification is not ready.' });
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });

  it('202 with an empty body is still a review in progress, never an answer', async () => {
    fetchMock.mockResolvedValueOnce(new Response('', { status: 202 }));
    expect(await realDecisionsClient.answer('d-1', { answer: 'approve' }))
      .toMatchObject({ kind: 'review', review: null, decision: null });
  });

  it('202 with a non-JSON body or an invalid review is still a review in progress', async () => {
    fetchMock.mockResolvedValueOnce(new Response('accepted', { status: 202 }));
    expect((await realDecisionsClient.answer('d-1', { answer: 'approve' })).kind).toBe('review');
    fetchMock.mockResolvedValueOnce(jsonResponse({ decision: wireDecision, review: 'nope' }, 202));
    expect(await realDecisionsClient.answer('d-1', { answer: 'approve' })).toMatchObject({ kind: 'review', review: null });
  });

  it('422 without {reason} shows the message or error it did send', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse({ message: 'Verification is stale.' }, 422));
    expect(await realDecisionsClient.answer('d-1', { answer: 'approve' })).toMatchObject({ kind: 'refused', reason: 'Verification is stale.' });
    fetchMock.mockResolvedValueOnce(jsonResponse({ error: 'No candidate.' }, 422));
    expect(await realDecisionsClient.answer('d-1', { answer: 'approve' })).toMatchObject({ kind: 'refused', reason: 'No candidate.' });
    fetchMock.mockResolvedValueOnce(new Response('', { status: 422 }));
    expect(await realDecisionsClient.answer('d-1', { answer: 'approve' })).toMatchObject({ kind: 'refused', reason: null });
  });

  it('any other 2xx is not claimed as an answer', async () => {
    fetchMock.mockResolvedValueOnce(new Response('{}', { status: 201 }));
    await expect(realDecisionsClient.answer('d-1', { answer: 'approve' })).rejects.toThrow(/201/);
  });

  it('409 still throws DecisionConflictError', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse('Decision already resolved', 409));
    await expect(realDecisionsClient.answer('d-1', { answer: 'approve' })).rejects.toBeInstanceOf(DecisionConflictError);
  });

  it('other failures still throw', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse({ message: 'boom' }, 500));
    await expect(realDecisionsClient.answer('d-1', { answer: 'approve' })).rejects.toThrow('boom');
  });

  it('a text/plain failure says what the daemon said, not "Unknown error"', async () => {
    const plain = (body: string, status: number) => new Response(body, { status, headers: { 'Content-Type': 'text/plain' } });
    fetchMock.mockResolvedValueOnce(plain('Tier-2 decisions require the owner', 403));
    await expect(realDecisionsClient.answer('d-1', { answer: 'approve' })).rejects.toThrow('Tier-2 decisions require the owner');
    fetchMock.mockResolvedValueOnce(plain('x'.repeat(2000), 500));
    const long = await realDecisionsClient.answer('d-1', { answer: 'approve' }).catch((e: Error) => e.message);
    expect(String(long).length).toBeLessThanOrEqual(281);
    // An HTML error page or an empty body is not shown: the status is.
    fetchMock.mockResolvedValueOnce(plain('<html><body>Bad gateway</body></html>', 502));
    await expect(realDecisionsClient.answer('d-1', { answer: 'approve' })).rejects.toThrow('HTTP 502');
    fetchMock.mockResolvedValueOnce(plain('', 500));
    await expect(realDecisionsClient.answer('d-1', { answer: 'approve' })).rejects.toThrow('HTTP 500');
  });
});

describe('realDecisionsClient reviews', () => {
  it('list() carries ownerReviews so a reloaded window restores the pending state', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse({
      items: [wireDecision],
      summary: { total_pending: 1, handled_count: 0, goals_in_flight: 0, goals_needing_attention: 0, oldest_pending_at: null },
      ownerReviews: [wireReview],
    }));
    const res = await realDecisionsClient.list();
    expect(res.owner_reviews?.map(r => r.jobId)).toEqual(['job-1']);
  });

  it('list() without ownerReviews gives an empty list (older daemons)', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse({
      items: [], summary: { total_pending: 0, handled_count: 0, goals_in_flight: 0, goals_needing_attention: 0, oldest_pending_at: null },
    }));
    expect((await realDecisionsClient.list()).owner_reviews).toEqual([]);
  });

  it('review() returns the view, or null on 404', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse(wireReview));
    expect((await realDecisionsClient.review('d-1'))?.state).toBe('running');
    expect(fetchMock.mock.calls[0][0]).toBe('http://daemon.test/api/decisions/d-1/review');
    fetchMock.mockResolvedValueOnce(jsonResponse({ message: 'none' }, 404));
    expect(await realDecisionsClient.review('d-1')).toBeNull();
  });

  it('coerces numbers and bounds the reviewer so formatting can never throw', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse({
      ...wireReview, spentUsd: '0.05', elapsedSecs: 'abc', heldUsd: null, reviewsOfThisCommit: undefined,
      maxReviewsPerCommit: '3', currentReviewer: `\u202eevil${'m'.repeat(200)}`, timeLimitSecs: Infinity,
    }));
    const r = (await realDecisionsClient.review('d-1'))!;
    expect(r.spentUsd).toBe(0.05);
    expect(r.elapsedSecs).toBeNull();
    expect(r.heldUsd).toBeNull();
    expect(r.reviewsOfThisCommit).toBe(0);
    expect(r.maxReviewsPerCommit).toBe(3);
    expect(r.currentReviewer!.length).toBeLessThanOrEqual(80);
    expect(r.currentReviewer).not.toContain('\u202e');
    expect(() => (r.spentUsd ?? 0).toFixed(2)).not.toThrow();
  });

  it('list() passes approveStartsReview through per item', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse({
      items: [{ ...wireDecision, approveStartsReview: true }, { ...wireDecision, id: 'd-2', approveStartsReview: false }, { ...wireDecision, id: 'd-3' }],
      summary: { total_pending: 3, handled_count: 0, goals_in_flight: 0, goals_needing_attention: 0, oldest_pending_at: null },
    }));
    const res = await realDecisionsClient.list();
    expect(res.decisions.map(d => approveStartsReview(d))).toEqual([true, false, false]);
  });

  it('reads reviewAgainBlocked, and only the two known reasons', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse({ ...wireReview, state: 'not_approved', reviewAgainBlocked: 'changes_requested' }));
    expect((await realDecisionsClient.review('d-1'))!.reviewAgainBlocked).toBe('changes_requested');
    fetchMock.mockResolvedValueOnce(jsonResponse({ ...wireReview, state: 'uncertain', reviewAgainBlocked: 'cap_reached' }));
    expect((await realDecisionsClient.review('d-1'))!.reviewAgainBlocked).toBe('cap_reached');
    fetchMock.mockResolvedValueOnce(jsonResponse({ ...wireReview, reviewAgainBlocked: '<b>something else</b>' }));
    expect((await realDecisionsClient.review('d-1'))!.reviewAgainBlocked).toBeNull();
    fetchMock.mockResolvedValueOnce(jsonResponse(wireReview));
    expect((await realDecisionsClient.review('d-1'))!.reviewAgainBlocked).toBeNull();
  });

  it('bounds the reason and findings', async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse({
      ...wireReview, state: 'not_approved', reason: 'x'.repeat(900),
      findings: Array.from({ length: 14 }, (_, i) => `finding ${i}`),
    }));
    const r = (await realDecisionsClient.review('d-1'))!;
    expect(r.reason!.length).toBeLessThanOrEqual(601);
    expect(r.findings).toHaveLength(10);
  });
});
