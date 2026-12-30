/**
 * Decision Inbox — real daemon client (Lane L4, default since the real-API
 * swap). The mock stays behind VITE_DECISIONS_MOCK=1 for development.
 *
 * Auth: Bearer token via loadDaemonToken() from lib/api.ts — the proven,
 * cached path every other surface uses (never a separate IPC invoke).
 *
 * Wire mapping (cited to the Rust handlers):
 *  - GET  /api/decisions[?all=1] → { items, summary }
 *    (routes/decisions.rs:46-51, 101-114) — flattened here into
 *    DecisionsResponse for the UI.
 *  - POST /api/decisions/{id}/answer with camelCase body
 *    { answer, note?, choiceId?, inputText? } (routes/decisions.rs:53-60);
 *    response { decision, effect, effectError } (routes/decisions.rs:62-71).
 *    409 = already resolved (routes/decisions.rs:89-97).
 *  - GET  /api/decisions/history → { items, nextBefore }
 *    (routes/decisions.rs:79-85, 154-164).
 *  - Evidence digest: GET /api/projects/{pid}/cards/{gid} →
 *    metadataJson.dispatch_evidence.verdict.evidence_digest — the ONE
 *    canonical record (#466/#458; legacy metadataJson.verification read only
 *    as a fallback for pre-consolidation goals). CardResponse camelCase,
 *    routes/cards.rs:57-73; digest schema verification/digest.rs:89-107.
 */

import { getApiBaseUrl, loadDaemonToken } from '../../../lib/api';
import type {
  AnswerBody,
  AnswerOptions,
  AnswerOutcome,
  AttentionGoal,
  Decision,
  DecisionHistoryResponse,
  DecisionsClient,
  DecisionsResponse,
  DispatchEvidenceData,
  EvidenceDigestData,
  HistoryItem,
  InboxSummary,
} from './types';
import { MobileReview } from './mobileReview';
import { DecisionConflictError, conflictReasonFrom, plainReason } from './types';
import type { OwnerReviewView } from './types';

// ── Wire envelopes (daemon-side shapes before UI flattening) ────────────────

interface WireInboxResponse {
  items: Decision[];
  summary: InboxSummary;
  /** Absent on daemons older than wave 1 — flatten to []. */
  attentionGoals?: AttentionGoal[];
  /** Latest independent review per open approve_review (approve-then-review). */
  ownerReviews?: OwnerReviewView[];
}

interface WireAnswerResponse {
  decision: Decision;
  effect: string | null;
  effectError: string | null;
  /** 202 only: the review approving started (or found running). */
  review?: OwnerReviewView;
}

/** 422: refused with a reason; the decision is still open. */
interface WireRefusedResponse {
  decision: Decision;
  refused: true;
  reason?: string | null;
}

interface WireHistoryResponse {
  items: HistoryItem[];
  nextBefore: number | null;
}

/**
 * The last token a request here resolved. A `keepalive` send reuses it
 * without awaiting, so the request is issued inside the `pagehide` handler
 * itself rather than in a continuation the closing page may never run.
 */
let lastToken: string | null = null;

/** Statuses a caller handles itself instead of having them thrown. */
type Handled = 202 | 404 | 422;

/**
 * apiFetch-alike that surfaces the HTTP status: 409 is thrown as
 * DecisionConflictError (with the daemon's reason); any status in `handled`
 * comes back as `{ status, body }` for the caller to read; any other non-2xx
 * throws. The body is parsed as JSON when it is JSON, else left as text.
 */
async function decisionsRequest<T>(
  endpoint: string, options?: RequestInit, handled: readonly Handled[] = [], review?: MobileReview,
): Promise<{ status: number; body: T }> {
  const token = options?.keepalive && lastToken ? lastToken : await loadDaemonToken();
  lastToken = token;
  const headers: Record<string, string> = {
    'Content-Type': 'application/json',
    ...((options?.headers as Record<string, string>) ?? {}),
  };
  if (token) headers['Authorization'] = `Bearer ${token}`;
  const base = getApiBaseUrl();
  if (review) {
    // Bind the reviewed scope and POST to the same daemon and credential.
    // No marker on the GET, redirects, later holds or rejected previews.
    if (!token) throw new Error('Reconnect to review this request.');
    const fresh = await fetch(`${base}/api/decisions?all=1`, {
      headers: { ...headers }, cache: 'no-store', redirect: 'error',
    });
    if (fresh.status !== 200) throw new Error('Could not refresh the request.');
    const inbox: WireInboxResponse = await fresh.json();
    if (getApiBaseUrl() !== base || !review.consume(inbox?.items)) {
      throw new DecisionConflictError('This preview changed or closed. Review the latest request before approving.');
    }
    headers['X-Permagent-Reviewed-Decision'] = review.id;
  }
  const response = await fetch(`${base}${endpoint}`, {
    ...options, headers, ...(review ? { redirect: 'error' } : {}),
  });
  // The body is the daemon's reason (text/plain, routes/decisions.rs): carry
  // it, bounded and as plain text, so the card can say why in place.
  if (response.status === 409) {
    const body = await response.text().catch(() => '');
    throw new DecisionConflictError(conflictReasonFrom(body));
  }
  if (!response.ok && !(handled as readonly number[]).includes(response.status)) {
    // The daemon's errors are mostly text/plain; say what it said (bounded,
    // plain text) instead of "Unknown error".
    const raw = await response.text().catch(() => '');
    let message: string | null = null;
    try {
      const parsed = JSON.parse(raw) as { message?: unknown; error?: unknown } | null;
      const named = parsed && typeof parsed === 'object' ? (parsed.message ?? parsed.error) : null;
      if (typeof named === 'string') message = plainReason(named, 280);
    } catch {
      if (!/^\s*</.test(raw)) message = plainReason(raw, 280);
    }
    throw new Error(message || `HTTP ${response.status}`);
  }
  // Some mutation routes return a bare 2xx with an empty body; response.json()
  // rejects on empty input, turning those successes into client-side
  // "failures" (the #561/#568 incident class — same guard as lib/api apiFetch).
  const text = await response.text().catch(() => '');
  let body: unknown = undefined;
  if (text) { try { body = JSON.parse(text); } catch { body = text; } }
  return { status: response.status, body: body as T };
}

/** The common case: the body of a 2xx, everything else thrown. */
async function decisionsFetch<T>(endpoint: string, options?: RequestInit): Promise<T> {
  return (await decisionsRequest<T>(endpoint, options)).body;
}

function asDecision(d: unknown): Decision | null {
  return d && typeof d === 'object' && typeof (d as Decision).id === 'string' ? (d as Decision) : null;
}

/** A 422's reason: `reason`, else the usual error fields, else the text body. */
function refusalReason(res: unknown): string | null {
  if (typeof res === 'string') return plainReason(res);
  if (!res || typeof res !== 'object') return null;
  const o = res as Record<string, unknown>;
  const found = [o.reason, o.message, o.error].find(v => typeof v === 'string');
  return plainReason(found as string | undefined);
}

function num(v: unknown): number | null {
  const n = typeof v === 'string' && v.trim() !== '' ? Number(v) : v;
  return typeof n === 'number' && Number.isFinite(n) ? n : null;
}
function str(v: unknown, max: number): string | null {
  return typeof v === 'string' ? plainReason(v, max) : null;
}
/** Every state/outcome the UI branches on is a known string. */
const STATES = ['pending', 'running', 'approved', 'not_approved', 'uncertain', 'failed', 'cancelled', 'interrupted'];

/** A server review view made safe to show: plain-text reason and findings,
 *  bounded as the contract says (600 / 10 x 400, reviewer 80), and every
 *  numeric field a finite number (or 0/null) so formatting can never throw. */
export function normalizeReview(raw: OwnerReviewView): OwnerReviewView {
  const r = (raw ?? {}) as unknown as Record<string, unknown>;
  const state = typeof r.state === 'string' && STATES.includes(r.state) ? r.state : String(r.state ?? 'failed');
  return {
    jobId: typeof r.jobId === 'string' ? r.jobId : String(r.jobId ?? ''),
    decisionId: typeof r.decisionId === 'string' ? r.decisionId : String(r.decisionId ?? ''),
    goalId: typeof r.goalId === 'string' ? r.goalId : null,
    state: state as OwnerReviewView['state'],
    outcome: typeof r.outcome === 'string' ? (r.outcome as OwnerReviewView['outcome']) : null,
    reason: str(r.reason, 600),
    findings: (Array.isArray(r.findings) ? r.findings : []).slice(0, 10)
      .map(f => plainReason(typeof f === 'string' ? f : String(f), 400)).filter((f): f is string => !!f),
    candidateHead: str(r.candidateHead, 80), trunkHead: str(r.trunkHead, 80),
    createdAt: typeof r.createdAt === 'string' ? r.createdAt : null,
    startedAt: typeof r.startedAt === 'string' ? r.startedAt : null,
    finishedAt: typeof r.finishedAt === 'string' ? r.finishedAt : null,
    elapsedSecs: num(r.elapsedSecs), timeLimitSecs: num(r.timeLimitSecs),
    currentReviewer: str(r.currentReviewer, 80),
    spentUsd: num(r.spentUsd), heldUsd: num(r.heldUsd), commitSpentUsd: num(r.commitSpentUsd),
    reviewsOfThisCommit: num(r.reviewsOfThisCommit) ?? 0,
    maxReviewsPerCommit: num(r.maxReviewsPerCommit) ?? 0,
    canReviewAgain: r.canReviewAgain === true,
    reviewAgainBlocked: r.reviewAgainBlocked === 'changes_requested' || r.reviewAgainBlocked === 'cap_reached'
      ? r.reviewAgainBlocked : null,
    cancelNote: str(r.cancelNote, 600),
  };
}

interface WireCardMetadataResponse {
  metadataJson?: Record<string, unknown> | null;
}

// Coalesce concurrent card metadata fetches (e.g. evidence + dispatchEvidence
// mounting together for the same goal) without caching stale responses.
const inflightCardMeta = new Map<string, Promise<WireCardMetadataResponse>>();

function fetchCardMetadata(projectId: string, goalId: string): Promise<WireCardMetadataResponse> {
  const key = `${projectId}\0${goalId}`;
  const existing = inflightCardMeta.get(key);
  if (existing) return existing;
  const req = decisionsFetch<WireCardMetadataResponse>(
    `/api/projects/${encodeURIComponent(projectId)}/cards/${encodeURIComponent(goalId)}`,
  ).finally(() => {
    inflightCardMeta.delete(key);
  });
  inflightCardMeta.set(key, req);
  return req;
}

export const realDecisionsClient: DecisionsClient = {
  async list(opts?: { all?: boolean }): Promise<DecisionsResponse> {
    const { items, summary, attentionGoals, ownerReviews } = await decisionsFetch<WireInboxResponse>(
      `/api/decisions${opts?.all ? '?all=1' : ''}`,
      { cache: 'no-store', redirect: 'error' },
    );
    return {
      decisions: items,
      total_pending: summary.total_pending,
      handled_count: summary.handled_count,
      goals_in_flight: summary.goals_in_flight,
      goals_needing_attention: summary.goals_needing_attention ?? 0,
      attention_goals: attentionGoals ?? [],
      oldest_pending_at: summary.oldest_pending_at,
      // Windowed agent-only count (inbox redesign D3). Passed through only
      // when the daemon sends it, so older daemons flatten exactly as before.
      ...(summary.handled ? { handled: summary.handled } : {}),
      // Approve-then-review: restores a running review's state after reload.
      owner_reviews: (Array.isArray(ownerReviews) ? ownerReviews : []).map(normalizeReview),
    };
  },

  async answer(id: string, body: AnswerBody, opts?: AnswerOptions): Promise<AnswerOutcome> {
    const review = opts?.reviewed;
    if (review && (!(review instanceof MobileReview) || review.id !== id || opts?.keepalive
      || body.answer !== 'approve' || Object.keys(body).length !== 1)) {
      throw new DecisionConflictError('Open the request to approve it.');
    }
    // Wire body is camelCase (AnswerRequest rename_all, routes/decisions.rs:53-60).
    const wireBody: Record<string, unknown> = { answer: body.answer };
    if (body.note !== undefined) wireBody.note = body.note;
    if (body.choice_id !== undefined) wireBody.choiceId = body.choice_id;
    if (body.input_text !== undefined) wireBody.inputText = body.input_text;
    if (body.end_goal !== undefined) wireBody.endGoal = body.end_goal;
    const { status, body: res } = await decisionsRequest<WireAnswerResponse & WireRefusedResponse>(
      `/api/decisions/${encodeURIComponent(id)}/answer`,
      { method: 'POST', body: JSON.stringify(wireBody), ...(opts?.keepalive ? { keepalive: true } : {}) },
      [202, 422], review,
    );
    // The status alone decides what happened.
    if (status === 422) return { kind: 'refused', decision: asDecision(res?.decision), reason: refusalReason(res) };
    // 202: approving started (or found running) an independent review. The
    // decision is still open and nothing has landed — whatever the body holds.
    // A body without a usable review comes back as `review: null` and the
    // caller fetches it; it is never read as an answer.
    if (status === 202) {
      const r = res && typeof res === 'object' ? res.review : null;
      return {
        kind: 'review', decision: asDecision(res?.decision), effect: null, effect_error: null,
        review: r && typeof r === 'object' ? normalizeReview(r) : null,
      };
    }
    if (status !== 200) throw new Error(`Unexpected response (HTTP ${status}) to the answer`);
    if (review && (res?.decision?.id !== id || res.decision.status !== 'answered' || res.decision.answer !== 'approve')) {
      throw new Error('Could not confirm the recorded approval.');
    }
    return { kind: 'answered', decision: res.decision, effect: res.effect, effect_error: res.effectError };
  },

  async review(id: string): Promise<OwnerReviewView | null> {
    const { status, body } = await decisionsRequest<OwnerReviewView>(`/api/decisions/${encodeURIComponent(id)}/review`, undefined, [404]);
    return status === 404 || !body || typeof body !== 'object' ? null : normalizeReview(body);
  },

  async history(): Promise<DecisionHistoryResponse> {
    const res = await decisionsFetch<WireHistoryResponse>('/api/decisions/history');
    return { items: res.items, next_before: res.nextBefore };
  },

  async evidence(projectId: string, goalId: string): Promise<EvidenceDigestData | null> {
    try {
      const card = await fetchCardMetadata(projectId, goalId);
      // #466 single-source: the verifier appends its verdict onto
      // dispatch_evidence. The legacy top-level `verification` key is read as
      // a fallback so goals verified before the consolidation still render.
      const evidence = card.metadataJson?.dispatch_evidence as
        | { verdict?: { evidence_digest?: EvidenceDigestData } }
        | undefined;
      const legacy = card.metadataJson?.verification as
        | { evidence_digest?: EvidenceDigestData }
        | undefined;
      const digest = evidence?.verdict?.evidence_digest ?? legacy?.evidence_digest;
      // Minimal shape check before handing to the renderer.
      if (digest && digest.checks_summary && typeof digest.verifier_summary === 'string') {
        return digest;
      }
      return null;
    } catch {
      return null; // missing card / no verification yet — evidence simply absent
    }
  },

  async dispatchEvidence(projectId: string, goalId: string): Promise<DispatchEvidenceData | null> {
    try {
      const card = await fetchCardMetadata(projectId, goalId);
      const ev = card.metadataJson?.dispatch_evidence as DispatchEvidenceData | undefined;
      // Minimal shape check before handing to the renderer.
      if (ev && Array.isArray(ev.commits) && typeof ev.diffstat === 'string') {
        return ev;
      }
      return null;
    } catch {
      return null; // missing card / no dispatch evidence — simply absent
    }
  },

  async discardStaged(id: string): Promise<void> {
    // D29: drops the spoken proposal and leaves the decision open to answer.
    // No body, no answer — this route cannot resolve anything.
    await decisionsFetch(`/api/decisions/${encodeURIComponent(id)}/staged`, { method: 'DELETE' });
  },

  async cancelGoal(projectId: string, goalId: string): Promise<void> {
    // #490: kills the worker if running and moves the goal to Cancelled. The
    // backend supersedes this (and any other) open decision for the goal.
    await decisionsFetch(
      `/api/projects/${encodeURIComponent(projectId)}/cards/${encodeURIComponent(goalId)}/cancel`,
      { method: 'POST' },
    );
  },
};

const useMock = import.meta.env.VITE_DECISIONS_MOCK === '1';

// Keep fixture initialization and strings out of the normal release graph.
// A static import executes mock module side effects even when useMock is false.
const mockClient = () => import('./mockDecisions').then(module => module.mockDecisionsClient);

export const decisionsClient: DecisionsClient = useMock
  ? {
      list: async (...args) => (await mockClient()).list(...args),
      answer: async (...args) => (await mockClient()).answer(...args),
      history: async () => (await mockClient()).history(),
      evidence: async (...args) => (await mockClient()).evidence(...args),
      dispatchEvidence: async (...args) => (await mockClient()).dispatchEvidence(...args),
      cancelGoal: async (...args) => (await mockClient()).cancelGoal(...args),
      discardStaged: async (...args) => (await mockClient()).discardStaged(...args),
      review: async (...args) => (await mockClient()).review(...args),
    }
  : realDecisionsClient;
