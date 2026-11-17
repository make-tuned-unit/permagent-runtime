/**
 * Decision Inbox — mock server (Lane L4).
 *
 * Selected by VITE_DECISIONS_MOCK=1 (see client.ts). Speaks the SAME shapes
 * as the real client (post-swap wire vocabulary: kinds approve_review/choice/
 * unblock/risk_gate, payload-carried options, card-carried evidence digest).
 * In-memory fixtures with ~300ms latency, real answer mutation, and a 409
 * already-resolved path. Fixture text deliberately includes literal
 * **markdown** and an unlinked URL to prove the S2 plain-text rendering rule.
 */

import type {
  AnswerBody,
  AnswerOutcome,
  Decision,
  DecisionHistoryResponse,
  DecisionsClient,
  DecisionsResponse,
  DispatchEvidenceData,
  EvidenceDigestData,
  HistoryItem,
  OwnerReviewView,
} from './types';
import { DecisionConflictError } from './types';

const LATENCY_MS = 300;
const sleep = (ms: number) => new Promise<void>(r => setTimeout(r, ms));

function minutesAgo(min: number): string {
  return new Date(Date.now() - min * 60_000).toISOString();
}

function openDecision(partial: Partial<Decision> & Pick<Decision, 'id' | 'kind' | 'headline' | 'created_at'>): Decision {
  return {
    goal_id: null,
    project_id: null,
    tier: 2,
    detail: '',
    payload: {},
    rank: null,
    status: 'open',
    answer: null,
    answer_note: null,
    answer_choice_id: null,
    answer_input: null,
    acted_by: null,
    resolved_at: null,
    goal_title: null,
    ...partial,
  };
}

// ── Pending fixtures (ranked order) ─────────────────────────────────────────

const PENDING: Decision[] = [
  openDecision({
    id: 'dec-001',
    kind: 'approve_review',
    approveStartsReview: true,
    goal_id: 'goal-queue-saving',
    project_id: 'proj-permagent',
    goal_title: 'Decision queue saving',
    rank: 0.95,
    headline: 'Ship the change: decision queue saving',
    detail:
      "This goal's work is finished and waiting for your review. Check the evidence, then approve to mark it " +
      'done or reject to send it back for another attempt.',
    created_at: minutesAgo(192),
  }),
  openDecision({
    id: 'dec-002-conflict',
    kind: 'risk_gate',
    rank: 0.9,
    headline: 'Spend a little more: voice speed experiment wants $10 extra',
    detail:
      "The experiment paused at its budget limit just before the last measurement.\n\nRequested by: your agent",
    payload: {
      action_class: 'budget_increase',
      description: 'Raise the experiment budget from $15 to $25',
      requested_by: 'your agent',
    },
    created_at: minutesAgo(100),
  }),
  openDecision({
    id: 'dec-003',
    kind: 'choice',
    rank: 0.8,
    headline: 'Pick a path: where to keep your decision history',
    detail:
      'Two workable options with different trade-offs; your agent needs you to choose one.\n' +
      'Options:\n' +
      '- opt-existing-db: Keep it in the existing database — reuses the database you already back up; simplest, ready today.\n' +
      '- opt-separate-file: Keep it in a separate file — keeps history out of the main database, but adds a new file to back up.',
    payload: {
      question: 'Pick a path: where to keep your decision history',
      options: [
        { id: 'opt-existing-db', label: 'Keep it in the existing database' },
        { id: 'opt-separate-file', label: 'Keep it in a separate file' },
      ],
      default: 'opt-existing-db',
    },
    created_at: minutesAgo(75),
  }),
  openDecision({
    id: 'dec-004',
    kind: 'unblock',
    goal_id: 'goal-pg-migrations',
    project_id: 'proj-permagent',
    goal_title: 'Phase 2 migrations',
    rank: 0.7,
    headline: 'Answer a question so work can continue: which database version',
    detail:
      'Which Postgres version is the prod target — 15 or 16? The migration syntax differs.\n\n' +
      'Requested by: one of your agent’s workers (session w3, idle 48 minutes)',
    payload: { reason: 'stuck' },
    created_at: minutesAgo(48),
  }),
  // The 2026-09-25 screenshot case: a goal parked by its wall-clock cap with
  // nothing salvaged. The headline is the daemon's own (quoted, cut at 80);
  // the body must show neither it nor this detail.
  openDecision({
    id: 'dec-004a-wallclock',
    kind: 'unblock',
    goal_id: 'goal-event-analytics',
    project_id: 'proj-events',
    goal_title:
      'Instrument event detail pages with cta_visible, scroll_depth analytics and event_id on event_cta_click',
    rank: 0.72,
    headline: '"Instrument event detail pages with cta_visible, scroll_depth analytics…" is out of budget and needs your direction'
      .slice(0, 79) + '…',
    detail:
      'Goal 01a0d5ea-8084-4c3e-9d0e-5b2f4c1f7a90 parked: wallclock cap exhausted (240s elapsed of 240s). ' +
      'Last error: worker exceeded its time bound; salvage: no commits past the dispatch baseline — nothing to salvage',
    payload: { reason: 'wallclock_cap', spent: 240, cap: 240 },
    created_at: minutesAgo(13),
  }),
  openDecision({
    id: 'dec-004c-tool',
    kind: 'tool_approval',
    rank: 0.66,
    headline: 'Run a shell command in the permagent-runtime repo',
    detail: 'developer__shell requested by chat session 20260925_14 (request req-8812)',
    payload: {
      session_id: '20260925_14',
      request_id: 'req-8812',
      tool_name: 'developer__shell',
      arguments: { command: 'git log --oneline -5', cwd: './example-project' },
    },
    created_at: minutesAgo(9),
  }),
  openDecision({
    id: 'dec-004d-delete',
    kind: 'risk_gate',
    goal_id: 'goal-old-spike',
    project_id: 'proj-permagent',
    goal_title: 'Spike: evaluate the old voice pipeline',
    rank: 0.64,
    headline: 'Delete the goal "Spike: evaluate the old voice pipeline"',
    detail: 'user_data_deletion of goal goal-old-spike',
    payload: {
      action_class: 'user_data_deletion',
      description: 'Delete the goal and its notes',
      requested_by: 'your agent',
    },
    created_at: minutesAgo(6),
  }),
  // Draft-carrying proposal — exercises "approve with edits" (payload.draft):
  // revise the text and accept (answer='edit'); the daemon learns the
  // draft→revision delta (edit-as-training). Fixture keeps `detail` == `draft`
  // so the edit box shows exactly what the user is revising.
  openDecision({
    id: 'dec-004b-draft',
    kind: 'automation_proposal',
    project_id: 'proj-permagent',
    rank: 0.68,
    headline: 'Automate your morning git sync?',
    detail: "You've run `git status && git pull` 3 times this week.",
    payload: {
      normalized_command: 'git status && git pull',
      occurrence_count: 3,
      exemplars: ['git status && git pull'],
      draft: "You've run `git status && git pull` 3 times this week.",
    },
    created_at: minutesAgo(44),
  }),
  // ── Filler approvals to exercise the 10-item cap + "+M more" ──
  ...[
    ['dec-005', 'Ship the change: clearer error words in the daemon log', 41],
    ['dec-006', 'Ship the change: faster startup for the morning check', 36],
    ['dec-007', 'Tidy up: remove two unused settings left from last month', 30],
    ['dec-008', 'Ship the change: nightly backup keeps one extra copy', 24],
    ['dec-009', 'Ship the change: the world view loads its map sooner', 18],
    ['dec-010', 'Tidy up: retire an old test that no longer proves anything', 11],
  ].map(([id, headline, age]) =>
    openDecision({
      id: id as string,
      kind: 'approve_review',
      approveStartsReview: true,
      goal_id: `goal-${id}`,
      project_id: 'proj-permagent',
      headline: headline as string,
      detail: 'Your agent finished this and is waiting on your go-ahead.',
      created_at: minutesAgo(age as number),
    }),
  ),
  // Overflow items beyond the 10 shown (drives "+3 more")
  ...[
    ['dec-011', 'Ship the change: spelling fixes in the setup guide', 9],
    ['dec-012', 'Tidy up: fold two duplicate helper functions into one', 7],
    ['dec-013', 'Ship the change: the doctor command checks one more thing', 4],
  ].map(([id, headline, age]) =>
    openDecision({
      id: id as string,
      kind: 'approve_review',
      headline: headline as string,
      detail: 'Your agent finished this and is waiting on your go-ahead.',
      created_at: minutesAgo(age as number),
    }),
  ),
];

// Read-only fixture surface for unit tests that need one example per shipped
// mock kind without recreating payloads by hand.
export const MOCK_PENDING_DECISIONS: readonly Decision[] = PENDING;

// ── Evidence digests (served via the goal card in the real daemon) ─────────

const DISPATCH_EVIDENCE: Record<string, DispatchEvidenceData> = {
  'goal-event-analytics': {
    worktree_path: './example-project/.worktrees/cli-01a0d5ea',
    baseline_commit: '9c21e0b',
    head_commit: null,
    commits: [],
    diffstat: '',
    files_changed: 0,
    insertions: 0,
    deletions: 0,
    push_target: null,
    worker_summary: '',
  },
  'goal-queue-saving': {
    worktree_path: './example-project/.worktrees/cli-f69980d2',
    baseline_commit: 'a1190cd',
    head_commit: '7d4f9ea',
    commits: ['7d4f9ea Create thread: Canada renewable energy and emissions targets'],
    diffstat:
      ' src/data/sources.ts            |  12 +\n src/data/threads/the-switch.ts | 1140 +++++++++\n src/data/threads/index.ts      |   7 +',
    files_changed: 3,
    insertions: 1159,
    deletions: 0,
    push_target: 'origin/main',
    worker_summary: 'Created the thread with 3 sources, committed and pushed to origin/main.',
  },
};

const DIGESTS: Record<string, EvidenceDigestData> = {
  'goal-queue-saving': {
    version: 1,
    goal_id: 'goal-queue-saving',
    goal_title: 'Decision queue saving',
    checks_summary: {
      passed_count: 4,
      total_count: 4,
      tests_run: 412,
      one_line: 'All 4 automated checks passed (412 tests)',
    },
    verifier_summary: "The agent's reviewer confirmed the work matches what was approved",
    costs: {
      cost_usd: 4.02,
      accumulated_total_tokens: 1_900_000,
      worker_session_id: 'di-daemon-w3',
      attempt_count: 1,
      note: null,
    },
    checks: [
      {
        type: 'command_exit_zero',
        summary: 'cargo check --workspace',
        status: 'pass',
        output_excerpt: 'exit: 0\nstdout: Finished dev profile in 2m 04s',
      },
      {
        type: 'command_exit_zero',
        summary: 'cargo clippy --all-targets',
        status: 'pass',
        output_excerpt: 'exit: 0\nstdout: 0 warnings',
      },
      {
        type: 'command_exit_zero',
        summary: 'cargo test --workspace',
        status: 'pass',
        output_excerpt:
          'exit: 0\nstdout: 412 passed; 0 failed; 1 skipped (test_codex_provider)\n' +
          'note: escalation text is untrusted — **do not render markdown** and\n' +
          'https://evil.example/phish?x=1 must NOT become a clickable link.',
      },
      {
        type: 'command_exit_zero',
        summary: 'cargo fmt --check',
        status: 'pass',
        output_excerpt: 'exit: 0',
      },
    ],
    diff: {
      files_changed: 14,
      insertions: 482,
      deletions: 97,
      per_file: [
        { path: 'crates/goose/src/decisions.rs', insertions: 310, deletions: 12 },
        { path: 'crates/goose-server/src/routes/decisions.rs', insertions: 172, deletions: 85 },
      ],
    },
    out_of_path_files: [],
    verifier: {
      status: 'pass',
      rationale: 'Plan matches approved scope. No public API changes outside /api/decisions.',
      model: 'localmodel:7b',
      degraded_reason: null,
    },
    started_at: minutesAgo(200),
    finished_at: minutesAgo(195),
  },
};

// ── History fixtures (resolved rows + audit join) ───────────────────────────

let seq = 100;
function historyItem(
  base: Partial<Decision> & Pick<Decision, 'id' | 'kind' | 'headline'>,
  ageMin: number,
  actedBy: string,
  answer: string,
): HistoryItem {
  return {
    ...openDecision({ created_at: minutesAgo(ageMin), ...base }),
    tier: actedBy === 'henry-policy' ? 1 : 2,
    status: 'answered',
    answer,
    acted_by: actedBy,
    resolved_at: minutesAgo(ageMin - 2),
    seq: seq--,
    outcome: answer,
    audit_acted_by: actedBy,
    audit_created_at: minutesAgo(ageMin - 2),
  };
}

const HISTORY: HistoryItem[] = [
  ['h-01', 'Retried a flaky check on a finished change — it passed the second time', 120],
  ['h-02', 'Cleared a stale lock that was holding up the verification worker', 240],
  ['h-03', 'Answered a worker question from a decision you already made (database pool size)', 360],
  ['h-04', 'Restarted a worker that had gone quiet for 20 minutes', 410],
  ['h-05', 'Refreshed a login that was about to expire', 480],
  ['h-06', 'Filed away the finished "world map speedup" goal and its notes', 520],
  ['h-07', 'Skipped a duplicate task that two workers had both picked up', 610],
].map(([id, headline, age]) =>
  historyItem(
    { id: id as string, kind: 'unblock', headline: headline as string },
    age as number,
    'henry-policy',
    'approve',
  ),
);

// ── Mock client ─────────────────────────────────────────────────────────────

// Dev/screenshot knob: ?decisions=empty starts the mock with nothing pending.
const startEmpty =
  typeof window !== 'undefined' &&
  new URLSearchParams(window.location.search).get('decisions') === 'empty';

const pending: Decision[] = startEmpty ? [] : [...PENDING];
const resolved: HistoryItem[] = [...HISTORY];

const LIST_CAP = 10;

/** Approve-then-review in the mock: approving a goal starts a review that
 *  runs for MOCK_REVIEW_MS and then approves (the goal lands on the next
 *  approve). Latest job per decision. */
const MOCK_REVIEW_MS = 20_000;
const reviews = new Map<string, OwnerReviewView>();
function mockReview(decisionId: string, goalId: string | null): OwnerReviewView {
  const now = new Date().toISOString();
  return {
    jobId: `mock-review-${decisionId}-${Date.now()}`, decisionId, goalId, state: 'running', outcome: null,
    reason: null, findings: [], candidateHead: 'a1b2c3d', trunkHead: '9f8e7d6', createdAt: now, startedAt: now,
    finishedAt: null, elapsedSecs: 0, timeLimitSecs: 600, currentReviewer: 'Independent reviewer (mock)',
    spentUsd: 0, heldUsd: 0.05, commitSpentUsd: 0, reviewsOfThisCommit: 1, maxReviewsPerCommit: 3,
    canReviewAgain: false, reviewAgainBlocked: null, cancelNote: 'Sending back stops the review. Money already spent on it is not refunded.',
  };
}
function advance(r: OwnerReviewView): OwnerReviewView {
  if (r.state !== 'running' || !r.startedAt) return r;
  const ms = Date.now() - Date.parse(r.startedAt);
  if (ms < MOCK_REVIEW_MS) return { ...r, elapsedSecs: Math.floor(ms / 1000), spentUsd: Math.round((ms / MOCK_REVIEW_MS) * 3) / 100 };
  return { ...r, state: 'approved', outcome: 'approved', elapsedSecs: Math.floor(MOCK_REVIEW_MS / 1000), finishedAt: new Date().toISOString(), spentUsd: 0.03 };
}

export const mockDecisionsClient: DecisionsClient = {
  async list(opts?: { all?: boolean }): Promise<DecisionsResponse> {
    await sleep(LATENCY_MS);
    const oldest = pending.length
      ? pending.reduce((a, b) => (a.created_at < b.created_at ? a : b)).created_at
      : null;
    return {
      decisions: (opts?.all ? pending : pending.slice(0, LIST_CAP)).map(d => ({ ...d })),
      total_pending: pending.length,
      handled_count: resolved.length,
      // The redesign's windowed agent-only count (daemon lane D3): since the
      // most recent 9 PM, agent-resolved rows only.
      handled: (() => {
        const since = new Date();
        if (since.getHours() < 21) since.setDate(since.getDate() - 1);
        since.setHours(21, 0, 0, 0);
        const count = resolved.filter(r => r.acted_by === 'henry-policy' && (r.resolved_at ?? '') >= since.toISOString()).length;
        return { count, since: since.toISOString() };
      })(),
      goals_in_flight: 6,
      goals_needing_attention: 0,
      attention_goals: [],
      oldest_pending_at: oldest,
      owner_reviews: [...reviews.values()].map(advance),
    };
  },

  async answer(id: string, body: AnswerBody): Promise<AnswerOutcome> {
    await sleep(LATENCY_MS);
    const idx = pending.findIndex(d => d.id === id);
    if (idx === -1) throw new DecisionConflictError();
    // Approve-then-review: approving a goal first starts (or finds running)
    // an independent review — 202, the decision stays open. Once that review
    // has approved, the next approve lands it (200, below).
    if (pending[idx].kind === 'approve_review' && pending[idx].approveStartsReview === true && body.answer === 'approve') {
      const existing = reviews.get(id);
      const current = existing ? advance(existing) : null;
      if (!current || (current.state !== 'approved')) {
        const review = current && current.state === 'running' ? current : mockReview(id, pending[idx].goal_id);
        reviews.set(id, review);
        return { kind: 'review', decision: { ...pending[idx] }, effect: null, effect_error: null, review };
      }
    }
    if (pending[idx].kind === 'approve_review' && body.answer === 'reject') {
      const existing = reviews.get(id);
      if (existing && existing.state === 'running') reviews.set(id, { ...advance(existing), state: 'cancelled', outcome: 'owner_rejected', finishedAt: new Date().toISOString() });
    }
    // 409 path: this fixture was "answered in another window" — resolve it
    // out from under the caller and report the conflict.
    if (id === 'dec-002-conflict') {
      const [gone] = pending.splice(idx, 1);
      resolved.unshift({
        ...gone,
        status: 'answered',
        answer: 'approve',
        acted_by: 'owner',
        resolved_at: new Date().toISOString(),
        seq: seq--,
        outcome: 'approve',
        audit_acted_by: 'owner',
        audit_created_at: new Date().toISOString(),
      });
      throw new DecisionConflictError();
    }
    const [d] = pending.splice(idx, 1);
    const done: HistoryItem = {
      ...d,
      status: 'answered',
      answer: body.answer,
      answer_note: body.note ?? null,
      answer_choice_id: body.choice_id ?? null,
      answer_input: body.input_text ?? null,
      acted_by: 'owner',
      resolved_at: new Date().toISOString(),
      seq: seq--,
      outcome: body.answer,
      audit_acted_by: 'owner',
      audit_created_at: new Date().toISOString(),
    };
    resolved.unshift(done);
    const effect =
      d.kind === 'approve_review' && body.answer === 'approve'
        ? 'goal approved: Review → Complete'
        : d.kind === 'automation_proposal' && body.answer === 'edit'
          ? 'automation proposal approved with edits'
          : d.kind === 'automation_proposal' && body.answer === 'approve'
            ? 'automation proposal approved'
            : null;
    return { kind: 'answered', decision: done, effect, effect_error: null };
  },

  async review(id: string): Promise<OwnerReviewView | null> {
    await sleep(LATENCY_MS);
    const r = reviews.get(id);
    return r ? advance(r) : null;
  },

  async history(): Promise<DecisionHistoryResponse> {
    await sleep(LATENCY_MS);
    return {
      items: resolved.map(d => ({ ...d })),
      next_before: resolved.length ? resolved[resolved.length - 1].seq : null,
    };
  },

  async evidence(_projectId: string, goalId: string): Promise<EvidenceDigestData | null> {
    await sleep(LATENCY_MS);
    return DIGESTS[goalId] ?? null;
  },

  async dispatchEvidence(
    _projectId: string,
    goalId: string,
  ): Promise<DispatchEvidenceData | null> {
    await sleep(LATENCY_MS);
    return DISPATCH_EVIDENCE[goalId] ?? null;
  },

  async cancelGoal(_projectId: string, _goalId: string): Promise<void> {
    await sleep(LATENCY_MS);
  },

  async discardStaged(id: string): Promise<void> {
    await sleep(LATENCY_MS);
    const d = pending.find(x => x.id === id);
    if (d) d.staged_answer = null;
  },
};
