import { useCallback, useEffect, useRef, useState } from 'react';
import type { ToolCall } from '../../lib/store';
import { font, radius, space } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { decisionsClient } from '../dashboard/decisions/client';
import { toolArgumentsText } from '../dashboard/decisions/decisionEffects';
import { humanToolName } from '../dashboard/decisions/decisionEvidence';
import type { Decision, DecisionsClient } from '../dashboard/decisions/types';

/**
 * The Approve / Deny controls on a tool card parked for the owner's approval.
 *
 * The daemon mirrors every needs-approval call as an open `tool_approval`
 * Decision keyed on the tool request id (`payload.request_id`). This answers
 * THAT decision through the Decision Inbox's own route
 * (`POST /api/decisions/{id}/answer`): no new auth path. Until the mirror is
 * found the buttons stay disabled, and if it never turns up the card says
 * where to answer instead of leaving the owner with a bare "Approval requested".
 *
 * One click, one answer: a ref (not state) guards the in-flight request, so a
 * double click, or Approve then Deny in the same tick, sends exactly one.
 *
 * Motion: nothing moves on its own. The panel enters once with `pa-enter`
 * (scale 0.97 -> 1 + opacity, Reduce Motion: a fade), the buttons use the
 * shared press feedback. All text is rendered as React text nodes.
 */

const LOOKUP_TRIES = 6;
const LOOKUP_EVERY_MS = 1500;
const ACTION_MAX = 600;

type Lookup = 'searching' | 'found' | 'missing';
type Outcome = null | 'approved' | 'denied';

function findApproval(decisions: Decision[], requestId: string): Decision | null {
  return decisions.find(d => d.kind === 'tool_approval' && d.status === 'open'
    && (d.payload as { request_id?: unknown } | null)?.request_id === requestId) ?? null;
}

/** The exact action: the tool and its arguments, bounded. */
export function exactActionText(call: ToolCall, decision: Decision | null): string {
  const raw = (decision ? toolArgumentsText(decision) : null) ?? safeJson(call.arguments);
  const args = raw && raw !== '{}' ? raw : '';
  const text = `${humanToolName(call.name)}${args ? `\n${args}` : ''}`;
  return text.length > ACTION_MAX ? `${text.slice(0, ACTION_MAX - 1)}…` : text;
}

function safeJson(v: unknown): string {
  try { return JSON.stringify(v, null, 2) ?? ''; } catch { return ''; }
}

export function ToolApprovalActions({ call, client = decisionsClient }: { call: ToolCall; client?: Pick<DecisionsClient, 'list' | 'answer'> }) {
  const { colors } = useTheme();
  const [lookup, setLookup] = useState<Lookup>('searching');
  const [decision, setDecision] = useState<Decision | null>(null);
  const [outcome, setOutcome] = useState<Outcome>(null);
  const [error, setError] = useState<string | null>(null);
  const inFlight = useRef(false);

  useEffect(() => {
    if (!call.id) { setLookup('missing'); return; }
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const attempt = async (n: number) => {
      let found: Decision | null = null;
      try {
        found = findApproval((await client.list()).decisions, call.id as string);
      } catch { /* retry below */ }
      if (cancelled) return;
      if (found) { setDecision(found); setLookup('found'); return; }
      if (n + 1 >= LOOKUP_TRIES) { setLookup('missing'); return; }
      timer = setTimeout(() => { void attempt(n + 1); }, LOOKUP_EVERY_MS);
    };
    void attempt(0);
    return () => { cancelled = true; if (timer) clearTimeout(timer); };
  }, [call.id, client]);

  const answer = useCallback(async (kind: 'approve' | 'reject') => {
    if (!decision || inFlight.current || outcome) return false;
    inFlight.current = true;
    setError(null);
    try {
      const res = await client.answer(decision.id, { answer: kind });
      if (res.kind === 'refused') {
        setError(res.reason ?? 'That could not be recorded. Try again, or answer it in the Decision Inbox on Home.');
        inFlight.current = false;
        return false;
      }
      setOutcome(kind === 'approve' ? 'approved' : 'denied');
      return true;
    } catch {
      setError('That did not go through. Try again, or answer it in the Decision Inbox on Home.');
      inFlight.current = false;
      return false;
    }
  }, [client, decision, outcome]);

  const reason = call.approvalPrompt
    ?? decision?.summary
    ?? decision?.headline
    ?? 'This action needs your okay before it runs.';

  const label: React.CSSProperties = { fontSize: 11, color: colors.textMuted, marginBottom: 2 };
  const block: React.CSSProperties = {
    margin: 0, padding: `${space.sm}px ${space.md}px`, borderRadius: radius.sm,
    backgroundColor: colors.codeBg, color: colors.text, fontFamily: font.mono, fontSize: 11,
    whiteSpace: 'pre-wrap', wordBreak: 'break-word', maxHeight: 160, overflowY: 'auto',
  };

  return (
    <div
      data-testid="tool-approval"
      className="pa-enter px-3 py-2 space-y-2"
      style={{ borderTop: `1px solid ${colors.border}` }}
    >
      <div>
        <div style={label}>Why it asks</div>
        <div data-testid="tool-approval-reason" style={{ fontSize: 12, color: colors.text, whiteSpace: 'pre-wrap', wordBreak: 'break-word' }}>{reason}</div>
      </div>
      <div>
        <div style={label}>Exact action</div>
        <pre data-testid="tool-approval-action" style={block}>{exactActionText(call, decision)}</pre>
      </div>
      {outcome ? (
        <div role="status" data-testid="tool-approval-outcome" style={{ fontSize: 12, color: colors.textMuted }}>
          {outcome === 'approved' ? 'Approved. Continuing.' : 'Denied. The agent is told it was refused.'}
        </div>
      ) : lookup === 'missing' ? (
        <div role="status" data-testid="tool-approval-missing" style={{ fontSize: 12, color: colors.textMuted }}>
          This request is not showing here yet. Answer it in the Decision Inbox on Home.
        </div>
      ) : (
        <div className="flex items-center gap-2">
          <Button
            colors={colors}
            variant="primary"
            size="small"
            disabled={lookup !== 'found'}
            onClick={() => answer('approve')}
            data-testid="tool-approval-approve"
          >
            Approve
          </Button>
          <Button
            colors={colors}
            variant="ghost"
            size="small"
            disabled={lookup !== 'found'}
            onClick={() => answer('reject')}
            data-testid="tool-approval-deny"
          >
            Deny
          </Button>
          {lookup === 'searching' && <span style={{ fontSize: 11, color: colors.textDim }}>Finding the request…</span>}
        </div>
      )}
      {error && <div role="alert" data-testid="tool-approval-error" style={{ fontSize: 12, color: colors.danger }}>{error}</div>}
    </div>
  );
}
