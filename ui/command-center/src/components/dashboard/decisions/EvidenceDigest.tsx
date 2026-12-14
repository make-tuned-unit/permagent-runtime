/**
 * Decision Inbox — layered evidence digest (Lane L4, amendment A3).
 *
 * Renders L2's machine-assembled EvidenceDigest
 * (crates/goose-server/src/verification/digest.rs:89-107), fetched lazily
 * from the goal card when the user expands "Evidence". Summary layer first
 * (server-built one-liners + dollars); raw check/diff/verifier output sits
 * collapsed beneath a "Show details" toggle.
 *
 * S2: raw layers render inside a <pre> as React text nodes only. Literal
 * **markdown** stays literal; URLs stay plain text; nothing is auto-linked.
 */

import { useEffect, useId, useState, type CSSProperties } from 'react';
import { control, font, radius, space, tabularNums, textSize, type } from '../../../styles/tokens';
import { useTheme } from '../../../styles/useTheme';
import { useCommandCenter } from '../../../lib/store';
import { Button } from '../../common/Button';
import { SkeletonText } from '../../common/Skeleton';
import { decisionsClient } from './client';
import type { DispatchEvidenceData, EvidenceDigestData, IndependentReviewDetail } from './types';
import { formatUsd } from './format';
import { Expand } from '../../common/Expand';

/**
 * GM1 (dagK): every worker session id this panel knows about must be one
 * click from its transcript (R5, agent transparency) — the same
 * switchToSession + openChatDock pattern Automate's run rows use
 * (AutomateView.tsx RunDetail.openConversation). Session ids only ever show
 * up inside the raw `<pre>` disclosure otherwise (S2: plain text only), so
 * this button lives in the visible summary layer instead.
 */
function OpenTranscriptButton({ sessionId }: { sessionId: string }) {
  const { colors } = useTheme();
  const switchToSession = useCommandCenter(s => s.switchToSession);
  const openChatDock = useCommandCenter(s => s.openChatDock);
  return (
    <Button size="small"
      colors={colors}
      variant="bare"
      type="button"
      flashSuccess={false}
      onClick={() => {
        switchToSession(sessionId).catch(err => console.error('[evidence] open session failed:', err));
        openChatDock();
      }}
      style={{
        '--pa-btn-fg': colors.accentText,
        '--pa-btn-fg-hover': colors.accentText,
        '--pa-btn-bg-hover': colors.cyanSoft,
        '--pa-btn-bg-active': colors.cyanGlow,
        // The label lines up with the text above: pull back by the pad.
        marginLeft: -control.small.padX,
        alignSelf: 'flex-start',
        fontFamily: font.body,
      } as CSSProperties}
    >
      Open transcript
    </Button>
  );
}

/**
 * Facts the caller already knows from the decision itself (a park's attempts
 * or time used). Each one REPLACES the digest's figure for the same thing:
 * the row states every fact once ("3 attempts · 3 attempts" was the defect).
 */
export interface LeadFacts {
  attempts?: number;
  /** Already human, e.g. "4 min". */
  timeUsed?: string;
}

/**
 * `compact` is the decision inbox's inline digest (⑥): one fact row
 * ("1 attempt · 4 min · 0 commits"), the check summary and the changed files,
 * with no raw disclosure — the sheet's "Open full evidence…" is that level.
 * The default (full) layout is GoalDetailModal's and is unchanged.
 */
export function EvidenceDigest({ projectId, goalId, compact = false, leadFacts = {} }: {
  projectId: string;
  goalId: string;
  compact?: boolean;
  leadFacts?: LeadFacts;
}) {
  const { colors } = useTheme();
  const [state, setState] = useState<
    | { kind: 'loading' }
    | { kind: 'none' }
    | { kind: 'ready'; digest: EvidenceDigestData | null; dispatch: DispatchEvidenceData | null }
  >({ kind: 'loading' });

  useEffect(() => {
    let cancelled = false;
    setState({ kind: 'loading' });
    // Two independent producers, fetched together: the deterministic dispatch
    // evidence (always present for a worktree+push goal) and the L2 verifier
    // digest (present only once the local grader has run).
    Promise.all([
      decisionsClient.evidence(projectId, goalId),
      decisionsClient.dispatchEvidence(projectId, goalId),
    ])
      .then(([digest, dispatch]) => {
        if (cancelled) return;
        setState(digest || dispatch ? { kind: 'ready', digest, dispatch } : { kind: 'none' });
      })
      .catch(() => { if (!cancelled) setState({ kind: 'none' }); });
    return () => { cancelled = true; };
  }, [projectId, goalId]);

  if (state.kind === 'loading') {
    // R2/U8: a skeleton in the final shape, not "Loading evidence…" text.
    return (
      <div data-testid="evidence-loading" style={{ marginTop: compact ? 0 : space.xl, maxWidth: 360 }}>
        <SkeletonText lines={2} />
      </div>
    );
  }
  if (state.kind === 'none') {
    const known = compactFacts(null, null, leadFacts);
    if (compact && known.length > 0) return <FactRow facts={known} />;
    return (
      <div style={{ marginTop: compact ? 0 : space.xl, fontSize: compact ? textSize.small : textSize.caption, color: compact ? colors.textMuted : colors.textDim, fontFamily: font.body }}>
        No verification evidence has been recorded for this item yet.
      </div>
    );
  }
  if (compact) return <CompactEvidence digest={state.digest} dispatch={state.dispatch} leadFacts={leadFacts} />;
  return (
    <>
      {state.dispatch && <DispatchEvidenceView ev={state.dispatch} />}
      {state.digest && <DigestView digest={state.digest} />}
    </>
  );
}

function plural(n: number, word: string): string {
  return `${n.toLocaleString('en-US')} ${word}${n === 1 ? '' : 's'}`;
}

function minutesBetween(a: string, b: string): string | null {
  const ms = Date.parse(b) - Date.parse(a);
  if (!Number.isFinite(ms) || ms < 0) return null;
  const min = Math.round(ms / 60_000);
  if (min < 1) return 'under a minute';
  return min < 60 ? `${min} min` : `${Math.floor(min / 60)} hr ${min % 60 ? `${min % 60} min` : ''}`.trim();
}

function FactRow({ facts }: { facts: string[] }) {
  const { colors } = useTheme();
  return (
    <div data-testid="evidence-facts" style={{ ...type.small, ...tabularNums, fontFamily: font.body, color: colors.text }}>
      {facts.join(' · ')}
    </div>
  );
}

const COMPACT_FILES = 5;

/** The one fact row, each fact once: the decision's own figure wins. */
function compactFacts(digest: EvidenceDigestData | null, dispatch: DispatchEvidenceData | null, lead: LeadFacts): string[] {
  const facts: string[] = [];
  const attempts = lead.attempts ?? digest?.costs.attempt_count;
  if (attempts != null) facts.push(plural(attempts, 'attempt'));
  if (lead.timeUsed) facts.push(`${lead.timeUsed} used`);
  else if (digest) {
    const took = minutesBetween(digest.started_at, digest.finished_at);
    if (took) facts.push(took);
  }
  if (dispatch) facts.push(plural(dispatch.commits.length, 'commit'));
  const files = dispatch?.files_changed ?? digest?.diff.files_changed;
  if (files != null) facts.push(`${plural(files, 'file')} changed`);
  if (digest?.costs.cost_usd != null) facts.push(formatUsd(digest.costs.cost_usd));
  return facts;
}

function CompactEvidence({ digest, dispatch, leadFacts }: {
  digest: EvidenceDigestData | null;
  dispatch: DispatchEvidenceData | null;
  leadFacts: LeadFacts;
}) {
  const { colors } = useTheme();
  const facts = compactFacts(digest, dispatch, leadFacts);
  const perFile = digest?.diff.per_file ?? [];
  const cs = digest?.checks_summary;
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: space.sm }}>
      <FactRow facts={facts} />
      {cs && (
        <div style={{ ...type.small, fontFamily: font.body, color: colors.textMuted }}>
          <SummaryRow ok={cs.total_count > 0 && cs.passed_count === cs.total_count} text={cs.one_line} />
        </div>
      )}
      {dispatch?.push_target && (
        <div style={{ ...type.small, fontFamily: font.body, color: colors.textMuted }}>
          Pushed to {dispatch.push_target}
        </div>
      )}
      {perFile.length > 0 && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: space.xxs }}>
          {perFile.slice(0, COMPACT_FILES).map(f => (
            <div key={f.path} style={{ display: 'flex', gap: space.md, fontFamily: font.mono, fontSize: textSize.caption, color: colors.textMuted, ...tabularNums }}>
              <span style={{ flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{f.path}</span>
              <span style={{ color: colors.success, flexShrink: 0 }}>+{f.insertions}</span>
              <span style={{ color: colors.danger, flexShrink: 0 }}>-{f.deletions}</span>
            </div>
          ))}
          {perFile.length > COMPACT_FILES && (
            <span style={{ fontSize: textSize.caption, color: colors.textDim }}>+{perFile.length - COMPACT_FILES} more</span>
          )}
        </div>
      )}
      {digest?.costs.worker_session_id && <OpenTranscriptButton sessionId={digest.costs.worker_session_id} />}
    </div>
  );
}

// ── Dispatch evidence (deterministic proof-of-work) ─────────────────────────

function DispatchEvidenceView({ ev }: { ev: DispatchEvidenceData }) {
  const { colors } = useTheme();
  const [showDetails, setShowDetails] = useState(false);
  const detailsId = useId();

  const pushed = !!ev.push_target;
  const head = ev.head_commit ?? '(unknown)';
  const headline =
    ev.commits.length === 0
      ? 'Worker exited cleanly but produced no commits.'
      : `Commit ${head} ${pushed ? `pushed to ${ev.push_target}` : 'committed to worktree (not pushed)'}`;
  const diffLine = `${ev.files_changed} file${ev.files_changed === 1 ? '' : 's'} changed, +${ev.insertions} / -${ev.deletions}`;

  return (
    <div style={{ marginTop: space.xl }}>
      <div style={{
        borderRadius: radius.sm, border: `1px solid ${colors.border}`,
        padding: `${space.lg}px 14px`, fontFamily: font.body, fontSize: textSize.caption,
        color: colors.textMuted, display: 'flex', flexDirection: 'column', gap: space.sm,
      }}>
        <SummaryRow ok={ev.commits.length > 0} text={headline} />
        <div style={{ color: colors.text, fontWeight: 500 }}>{diffLine}</div>
        {/* Disclosure toggle for the raw layer below: nothing to await, so it
            keeps the element and takes the shared `.pa-btn` interaction rules
            rather than the Button primitive's pending/success machinery. */}
        <button
          type="button"
          className="pa-btn"
          aria-expanded={showDetails}
          aria-controls={detailsId}
          onClick={() => setShowDetails(o => !o)}
          style={{
            '--pa-btn-bg': 'transparent',
            '--pa-btn-fg': showDetails ? colors.accentText : colors.textDim,
            '--pa-btn-border': 'transparent',
            '--pa-btn-bg-hover': 'transparent',
            '--pa-btn-fg-hover': showDetails ? colors.accentText : colors.textMuted,
            '--pa-btn-bg-active': 'transparent',
            '--pa-btn-pad': '0',
            '--pa-btn-radius': '0',
            '--pa-btn-weight': 400,
            alignSelf: 'flex-start',
            fontSize: textSize.micro, fontFamily: font.body,
          } as CSSProperties}
        >
          {showDetails ? 'Hide proof of work ▾' : 'Show proof of work ▸'}
        </button>
      </div>

      <Expand open={showDetails}>
<pre id={detailsId} style={{
          margin: '8px 0 0', borderRadius: radius.sm,
          background: colors.codeBg, padding: `${space.xl}px 14px`,
          fontFamily: font.mono, fontSize: textSize.micro, lineHeight: 1.6,
          color: colors.textMuted,
          whiteSpace: 'pre-wrap', wordBreak: 'break-word', userSelect: 'text',
        }}>
          <Section label="Commits" color={colors.codeText} />
          {ev.commits.length ? ev.commits.join('\n') : '(none above baseline)'}
          {'\n\n'}
          <Section label="Diff" color={colors.codeText} />
          {ev.diffstat.trim() || diffLine}
          {'\n\n'}
          <Section label="Worktree" color={colors.codeText} />
          {`${ev.worktree_path}\nbaseline: ${ev.baseline_commit}`}
          {ev.worker_summary.trim() && (
            <>
              {'\n\n'}
              <Section label="Worker Summary" color={colors.codeText} />
              {ev.worker_summary.trim()}
            </>
          )}
        </pre>
</Expand>
    </div>
  );
}

function DigestView({ digest }: { digest: EvidenceDigestData }) {
  const { colors } = useTheme();
  const [showDetails, setShowDetails] = useState(false);
  const detailsId = useId();

  const cs = digest.checks_summary;
  const checksOk = cs.total_count > 0 && cs.passed_count === cs.total_count;
  const verifierOk = digest.verifier.status === 'pass' && !digest.verifier.degraded_reason;
  // The cross-family second opinion. Absent on records written before the gate
  // existed, and on verdicts that never reached it.
  const review = digest.independent_review ?? null;

  // Dollars first; when no rate is configured the server sends cost_usd=null
  // with an explanatory note (digest.rs:165-191).
  const costLine =
    digest.costs.cost_usd != null
      ? `Cost so far: ${formatUsd(digest.costs.cost_usd)}`
      : digest.costs.accumulated_total_tokens != null
        ? `Cost so far: ${formatTokens(digest.costs.accumulated_total_tokens)} tokens (${digest.costs.note ?? 'no token rate configured'})`
        : `Cost so far: unknown (${digest.costs.note ?? 'worker token usage unavailable'})`;

  return (
    <div style={{ marginTop: space.xl }}>
      {/* Plain-language summary layer — server-built one-liners, verbatim */}
      <div style={{
        borderRadius: radius.sm, border: `1px solid ${colors.border}`,
        padding: `${space.lg}px 14px`, fontFamily: font.body, fontSize: textSize.caption,
        color: colors.textMuted, display: 'flex', flexDirection: 'column', gap: space.sm,
      }}>
        <SummaryRow ok={checksOk} text={cs.one_line} />
        <SummaryRow ok={verifierOk} text={digest.verifier_summary} />
        {review && <SummaryRow ok={review.decision === 'passed' && review.cross_family} text={review.one_line} />}
        <div style={{ color: colors.text, fontWeight: 500 }}>
          {costLine}
        </div>
        {/* Benchmark ask (dagK, Codex pattern): the actual changed FILES,
            visible without opening the raw disclosure — "N files changed"
            alone (the one-liner above, in `cs.one_line`'s neighbourhood) names
            a count, not what changed. Per-file hunks aren't in this digest
            (only aggregate insertions/deletions per file); showing lines
            here would fabricate detail the daemon never captured — flagged
            in the report as a possible follow-up capture point, not guessed
            at here. */}
        {digest.diff.per_file.length > 0 && (
          <div style={{ display: 'flex', flexDirection: 'column', gap: space.xxs }}>
            {digest.diff.per_file.map(f => (
              <div key={f.path} style={{ display: 'flex', gap: space.sm, fontFamily: font.mono, fontSize: textSize.micro }}>
                <span style={{ flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                  {f.path}
                </span>
                <span style={{ color: colors.success, flexShrink: 0 }}>+{f.insertions}</span>
                <span style={{ color: colors.danger, flexShrink: 0 }}>-{f.deletions}</span>
              </div>
            ))}
          </div>
        )}
        {digest.costs.worker_session_id && <OpenTranscriptButton sessionId={digest.costs.worker_session_id} />}
        {/* Disclosure toggle for the raw layer below: nothing to await, so it
            keeps the element and takes the shared `.pa-btn` interaction rules
            rather than the Button primitive's pending/success machinery. */}
        <button
          type="button"
          className="pa-btn"
          aria-expanded={showDetails}
          aria-controls={detailsId}
          onClick={() => setShowDetails(o => !o)}
          style={{
            '--pa-btn-bg': 'transparent',
            '--pa-btn-fg': showDetails ? colors.accentText : colors.textDim,
            '--pa-btn-border': 'transparent',
            '--pa-btn-bg-hover': 'transparent',
            '--pa-btn-fg-hover': showDetails ? colors.accentText : colors.textMuted,
            '--pa-btn-bg-active': 'transparent',
            '--pa-btn-pad': '0',
            '--pa-btn-radius': '0',
            '--pa-btn-weight': 400,
            alignSelf: 'flex-start',
            fontSize: textSize.micro, fontFamily: font.body,
          } as CSSProperties}
        >
          {showDetails ? 'Hide details ▾' : 'Show details ▸'}
        </button>
      </div>

      {/* Raw layer — plain text only */}
      <Expand open={showDetails}>
<pre id={detailsId} style={{
          margin: '8px 0 0', borderRadius: radius.sm,
          background: colors.codeBg, padding: `${space.xl}px 14px`,
          fontFamily: font.mono, fontSize: textSize.micro, lineHeight: 1.6,
          color: colors.textMuted,
          whiteSpace: 'pre-wrap', wordBreak: 'break-word', userSelect: 'text',
        }}>
          <Section label="Checks" color={colors.codeText} />
          {checksText(digest)}
          {'\n\n'}
          <Section label="Diff" color={colors.codeText} />
          {diffText(digest)}
          {'\n\n'}
          <Section label="Verifier" color={colors.codeText} />
          {verifierText(digest)}
          {'\n\n'}
          {review && (
            <>
              <Section label="Independent Review" color={colors.codeText} />
              {reviewText(review)}
              {'\n\n'}
            </>
          )}
          <Section label="Cost" color={colors.codeText} />
          {costText(digest)}
        </pre>
</Expand>
    </div>
  );
}

// ── Raw-layer text assembly (joins server strings; adds no new claims) ──────

function checksText(d: EvidenceDigestData): string {
  if (d.checks.length === 0) return '(no automated checks were declared)';
  return d.checks
    .map(c => `[${c.status}] ${c.summary} (${c.type})\n${c.output_excerpt || '(no output)'}`)
    .join('\n\n');
}

function diffText(d: EvidenceDigestData): string {
  const { diff } = d;
  const lines = [
    `${diff.files_changed} file${diff.files_changed === 1 ? '' : 's'} changed, +${diff.insertions} / -${diff.deletions}`,
    ...diff.per_file.map(f => `${f.path}  +${f.insertions} / -${f.deletions}`),
  ];
  if (d.out_of_path_files.length > 0) {
    lines.push('', 'Out-of-path files:', ...d.out_of_path_files);
  }
  return lines.join('\n');
}

function verifierText(d: EvidenceDigestData): string {
  const v = d.verifier;
  const lines = [`status: ${v.status} (model: ${v.model})`];
  if (v.degraded_reason) lines.push(`degraded: ${v.degraded_reason}`);
  if (v.rationale) lines.push(v.rationale);
  return lines.join('\n');
}

// Who reviewed, from which family, through which lenses, and what they found.
// Joins server strings; adds no claim the server did not make — in particular it
// never calls a same-family review independent.
function reviewText(r: IndependentReviewDetail): string {
  const lines = [
    `decision: ${r.decision} (${r.mode} rubric)`,
    r.reviewer
      ? `reviewer: ${r.reviewer} [${r.source}] — family ${r.reviewer_family || '?'} vs worker ${r.worker_family || '?'}${r.cross_family ? '' : ' (SAME family: not an independent cross-family review)'}`
      : 'reviewer: none could be chosen',
  ];
  if (r.lenses.length > 0) lines.push(`lenses: ${r.lenses.join(', ')}`);
  if (r.checked) lines.push(`checked: ${r.checked}`);
  if (r.estimated_cost_usd != null) lines.push(`estimated cost: ${formatUsd(r.estimated_cost_usd)}`);
  else if (r.reviewer) lines.push('estimated cost: unknown (the reviewer model has no published price)');
  if (r.reason) lines.push(`reason: ${r.reason}`);
  if (r.findings.length > 0) lines.push('', 'Findings:', ...r.findings.map(f => `- ${f}`));
  return lines.join('\n');
}

function costText(d: EvidenceDigestData): string {
  const c = d.costs;
  const lines: string[] = [];
  if (c.cost_usd != null) lines.push(`${formatUsd(c.cost_usd)} to date`);
  if (c.accumulated_total_tokens != null) lines.push(`${formatTokens(c.accumulated_total_tokens)} tokens`);
  lines.push(`attempts: ${c.attempt_count}`);
  if (c.worker_session_id) lines.push(`worker session: ${c.worker_session_id}`);
  if (c.note) lines.push(c.note);
  return lines.join('\n');
}

function formatTokens(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (n >= 1_000) return `${Math.round(n / 1_000)}K`;
  return String(n);
}

function SummaryRow({ ok, text }: { ok: boolean; text: string }) {
  const { colors } = useTheme();
  return (
    <div style={{ display: 'flex', gap: space.md, alignItems: 'baseline' }}>
      <span style={{ color: ok ? colors.success : colors.warning, flexShrink: 0 }}>
        {ok ? '✓' : '•'}
      </span>
      <span>{text}</span>
    </div>
  );
}

function Section({ label, color }: { label: string; color: string }) {
  return <span style={{ color, fontWeight: 600 }}>{label}{'\n'}</span>;
}
