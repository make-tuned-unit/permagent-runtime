/**
 * Approve-then-review, in place on the decision card.
 *
 * Approving a goal starts an independent, paid review; the goal lands only if
 * the reviewer approves. This is the card's side of that: a one-time note the
 * first time a goal approval is seen, then the review's state where the user
 * is already looking — never a fake progress bar, never "landed" before the
 * server says so. Everything the server sends is shown as plain text.
 */
import { useEffect, useRef, useState } from 'react';
import { FiLoader } from 'react-icons/fi';
import { font, radius, space, tabularNums, type } from '../../../styles/tokens';
import { useTheme } from '../../../styles/useTheme';
import { Button } from '../../common/Button';
import { humanDuration } from './decisionEvidence';
import { reviewDidNotApprove, reviewIsActive } from './types';
import type { OwnerReviewView } from './types';

const NOTE_KEY = 'permagent.decisions.approvalReviewNoteDismissed';

function readDismissed(): boolean {
  try { return localStorage.getItem(NOTE_KEY) === '1'; } catch { return false; }
}

/** Dollars, with an extra digit for sub-cent amounts so a cheap review is not "$0.00". */
export function reviewUsd(usd: number): string {
  return usd > 0 && usd < 0.01 ? `$${usd.toFixed(3)}` : `$${usd.toFixed(2)}`;
}

/** Why "Approve & Land" is not offered again for this change. A security fix
 *  has no send back to point to: its card offers only to decline it. */
export function blockedLine(review: OwnerReviewView, declinesFix = false): string {
  if (declinesFix) {
    if (review.reviewAgainBlocked === 'changes_requested') return 'The reviewer asked for changes, so this fix can only be declined.';
    if (review.reviewAgainBlocked === 'cap_reached') {
      return `This commit has been reviewed ${review.reviewsOfThisCommit} times, so this fix can only be declined.`;
    }
    return 'Another review isn\'t available for this change, so this fix can only be declined.';
  }
  if (review.reviewAgainBlocked === 'changes_requested') return 'The reviewer asked for changes — send the work back.';
  if (review.reviewAgainBlocked === 'cap_reached') {
    return `This commit has been reviewed ${review.reviewsOfThisCommit} times — send the work back.`;
  }
  return 'Another review isn\'t available for this change. Send it back with your reason.';
}

/** The first time the user meets a goal approval: what approving does and costs. */
export function ApprovalNote() {
  const { colors } = useTheme();
  const [dismissed, setDismissed] = useState(readDismissed);
  if (dismissed) return null;
  const dismiss = () => {
    setDismissed(true);
    try { localStorage.setItem(NOTE_KEY, '1'); } catch { /* a private window forgets it */ }
  };
  return (
    <div
      data-testid="approval-review-note"
      style={{
        display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: space.xl, flexWrap: 'wrap',
        padding: `${space.md}px ${space.xl}px`, borderRadius: radius.md,
        background: colors.fillSubtle, border: `1px solid ${colors.border}`, ...type.small, color: colors.text, maxWidth: '64ch',
      }}
    >
      <span style={{ minWidth: 0, flex: '1 1 20ch' }}>
        Approving a goal runs a paid independent review first, and the work lands only if the reviewer approves.
        The exact spend is shown on this card.
      </span>
      <Button colors={colors} variant="bare" flashSuccess={false} onClick={dismiss} style={{ fontFamily: font.body }}>
        Got it
      </Button>
    </div>
  );
}

/** Seconds elapsed, ticking once a second from the server's last reading. */
function useElapsed(review: OwnerReviewView | null, active: boolean): number | null {
  const base = useRef<{ job: OwnerReviewView | null; at: number }>({ job: null, at: Date.now() });
  if (base.current.job !== review) base.current = { job: review, at: Date.now() };
  const [, tick] = useState(0);
  useEffect(() => {
    if (!active) return;
    const id = setInterval(() => tick(n => n + 1), 1000);
    return () => clearInterval(id);
  }, [active]);
  if (!review || review.elapsedSecs == null) return null;
  return review.elapsedSecs + (active ? Math.max(0, (Date.now() - base.current.at) / 1000) : 0);
}

const HEADLINE: Record<string, string> = {
  approved: 'Independent review approved',
  not_approved: "Independent review didn't approve",
  uncertain: "Independent review couldn't decide",
  failed: "Independent review didn't finish",
  interrupted: 'Independent review was interrupted',
  cancelled: 'Independent review was stopped',
};

/** `declinesFix`: the card offers "Decline fix…" instead of "Send back". */
export function OwnerReviewPanel({ review, starting = false, declinesFix = false }: { review: OwnerReviewView | null; starting?: boolean; declinesFix?: boolean }) {
  const { colors } = useTheme();
  const active = reviewIsActive(review);
  const elapsed = useElapsed(review, active);
  if (!review && !starting) return null;

  const box = {
    display: 'flex', flexDirection: 'column', gap: space.sm,
    padding: `${space.md}px ${space.xl}px`, borderRadius: radius.md,
    background: colors.fillSubtle, border: `1px solid ${colors.border}`, ...type.small, color: colors.text,
    maxWidth: '64ch', overflowWrap: 'anywhere',
  } as const;

  if (!review || active) {
    const spent = review?.spentUsd;
    return (
      <div data-testid="owner-review" data-state={review?.state ?? 'starting'} style={box}>
        <div style={{ display: 'flex', alignItems: 'center', gap: space.md, flexWrap: 'wrap' }}>
          <FiLoader size={14} className="pa-spin" aria-hidden="true" style={{ color: colors.textMuted, flexShrink: 0 }} />
          {/* Announced on state changes only; the ticking figures sit outside it. */}
          <span role="status" aria-live="polite">
            {review ? 'Independent review running' : 'Starting the independent review'}
            {review?.currentReviewer ? ` with ${review.currentReviewer}` : ''}
          </span>
          {review && (
            <span data-testid="owner-review-ticker" aria-hidden="true" style={{ ...tabularNums, color: colors.textMuted }}>
              {elapsed != null ? `· ${humanDuration(elapsed)}` : ''}
              {review.timeLimitSecs ? ` · up to ${humanDuration(review.timeLimitSecs)}` : ''}
              {spent != null ? ` · ${reviewUsd(spent)} spent so far` : ''}
            </span>
          )}
        </div>
        {review && (
          <span style={{ color: colors.textMuted }}>
            The goal has not landed. The time limit is a ceiling, not an estimate. {declinesFix ? 'Declining the fix' : 'Send back'} stops the review.
          </span>
        )}
      </div>
    );
  }

  const spentLine = review.spentUsd != null ? `${reviewUsd(review.spentUsd)} spent on this review.` : null;
  const count = review.reviewsOfThisCommit > 0 ? `Review ${review.reviewsOfThisCommit} of ${review.maxReviewsPerCommit}.` : null;
  return (
    <div data-testid="owner-review" data-state={review.state} role="status" aria-live="polite" style={box}>
      <strong style={{ fontWeight: 600 }}>{HEADLINE[review.state] ?? 'Independent review finished'}</strong>
      {review.state === 'approved' && <span style={{ color: colors.textMuted }}>Landing now. It is done once the card resolves. {declinesFix ? 'Declining' : 'Sending back'} now may be too late: the work may already have landed.</span>}
      {review.reason && <span>{review.reason}</span>}
      {review.findings.length > 0 && (
        <ul data-testid="owner-review-findings" style={{ margin: 0, paddingLeft: space.xxl, display: 'flex', flexDirection: 'column', gap: space.xs }}>
          {review.findings.map((f, i) => <li key={i}>{f}</li>)}
        </ul>
      )}
      {(count || spentLine) && <span style={{ color: colors.textMuted }}>{[count, spentLine].filter(Boolean).join(' ')}</span>}
      {reviewDidNotApprove(review) && !review.canReviewAgain && (
        <span data-testid="owner-review-blocked" style={{ color: colors.textMuted }}>{blockedLine(review, declinesFix)}</span>
      )}
    </div>
  );
}
