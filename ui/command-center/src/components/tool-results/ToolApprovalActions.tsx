import { useCallback, useEffect, useRef, useState } from 'react';
import { useCommandCenter } from '../../lib/store';
import type { ToolCall } from '../../lib/store';
import { font, radius, space, textSize } from '../../styles/tokens';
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
 * Guards against an accidental or spoofed approval: the reason is sanitised
 * (bidi, zero-width and control characters stripped, length capped), the
 * request is matched on session id AND request id, the buttons ignore input for
 * ARM_DELAY_MS after they appear, nothing takes focus, Approve and Deny carry
 * equal visual weight, and no key handler answers (Enter in the composer never
 * reaches here). Until the owner channel ships, an approval prompt guards
 * against model mistakes and ordinary injection, not against an agent using its
 * shell to answer its own prompt.
 *
 * One click, one answer: a ref (not state) guards the in-flight request, so a
 * double click, or Approve then Deny in the same tick, sends exactly one.
 *
 * Motion: nothing moves on its own. The panel enters once with `pa-enter`
 * (scale 0.97 -> 1 + opacity, Reduce Motion: a fade), the buttons use the
 * shared press feedback. All text is rendered as React text nodes.
 */

/** Both buttons ignore input this long after the panel appears or its reason
 *  changes, so a click aimed at something else cannot land on them. */
export const ARM_DELAY_MS = 500;
const REASON_MAX = 300;
const LOOKUP_TRIES = 6;
const LOOKUP_EVERY_MS = 1500;
const ACTION_MAX = 600;

type Lookup = 'searching' | 'found' | 'missing';
type Outcome = null | 'approved' | 'denied';

/** The lookup asks for the whole open list (`?all=1`), not the default top-10
 *  page: a crowded inbox must never hide the approval a turn is parked on. */
/** The open approval for THIS call in THIS session: both ids must match, so a
 *  request id reused in another session can never be answered from here. */
function findApproval(decisions: Decision[], requestId: string, sessionId: string): Decision | null {
  return decisions.find(d => {
    const p = d.payload as { request_id?: unknown; session_id?: unknown } | null;
    return d.kind === 'tool_approval' && d.status === 'open'
      && p?.request_id === requestId && p?.session_id === sessionId;
  }) ?? null;
}

/** Display-safe text for untrusted strings (the gate's reason embeds an app's
 *  or page's own label): bidi overrides, zero-width and control characters are
 *  removed; newlines are kept only when `multiline`; length is capped. */
export function sanitizeApprovalText(raw: string, max: number, multiline = false): string {
  // eslint-disable-next-line no-control-regex
  let t = raw.replace(/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f-\u009f\u200b-\u200f\u202a-\u202e\u2060-\u2069\ufeff]/g, '');
  t = multiline ? t.replace(/\r\n?/g, '\n') : t.replace(/\s+/g, ' ');
  t = t.trim();
  return t.length > max ? `${t.slice(0, max - 1)}…` : t;
}

/** A Desktop Control call: after Approve it may still wait for its target app
 *  to be frontmost again (the owner just clicked in Permagent). */
export function isDesktopCall(name: string): boolean {
  const base = name.includes('__') ? name.slice(name.lastIndexOf('__') + 2) : name;
  return base === 'desktop_click' || base === 'desktop_type';
}

/** The target app named in the gate's reason (`"label" in "App" (Role)`): the
 *  LAST ` in "…" (` match, so a label cannot supply it. Sanitised, short. */
export function approvalTargetApp(prompt: string | undefined): string | null {
  if (!prompt) return null;
  const re = / in "((?:[^"\\]|\\.)*)" \(/g;
  let last: string | null = null;
  for (let m = re.exec(prompt); m; m = re.exec(prompt)) last = m[1];
  const app = last ? sanitizeApprovalText(last.replace(/\\(.)/g, '$1'), 40) : '';
  return app || null;
}

/** The exact action: the tool and its arguments, bounded. */
export function exactActionText(call: ToolCall, decision: Decision | null, limit = ACTION_MAX): string {
  const raw = (decision ? toolArgumentsText(decision) : null) ?? safeJson(call.arguments);
  const args = raw && raw !== '{}' ? raw : '';
  return sanitizeApprovalText(`${humanToolName(call.name)}${args ? `\n${args}` : ''}`, limit, true);
}

function safeJson(v: unknown): string {
  try { return JSON.stringify(v, null, 2) ?? ''; } catch { return ''; }
}

type ApprovalProps = { call: ToolCall; client?: Pick<DecisionsClient, 'list' | 'answer'>; sessionId?: string | null };

export function ToolApprovalActions({ call, client = decisionsClient, sessionId }: ApprovalProps) {
  const storeSession = useCommandCenter(s => s.chatSessionId);
  const session = sessionId ?? storeSession;
  // Change ownership synchronously. A previous decision must never be
  // actionable for even one render of a new request or conversation.
  return <BoundApproval key={JSON.stringify([session, call.id, call.name])}
    call={call} client={client} session={session} />;
}

function BoundApproval({ call, client, session }: {
  call: ToolCall; client: NonNullable<ApprovalProps['client']>; session: string | null;
}) {
  const { colors } = useTheme();
  const markAnswered = useCommandCenter(s => s.markApprovalAnswered);
  const [attemptId, retry] = useState(0);
  const [expanded, setExpanded] = useState(false);
  const [lookup, setLookup] = useState<Lookup>('searching');
  const [decision, setDecision] = useState<Decision | null>(null);
  const [outcome, setOutcome] = useState<Outcome>(null);
  const [error, setError] = useState<string | null>(null);
  const inFlight = useRef(false);

  useEffect(() => {
    if (!call.id || !session) { setLookup('missing'); return; }
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const attempt = async (n: number) => {
      let found: Decision | null = null;
      try {
        found = findApproval((await client.list({ all: true })).decisions, call.id as string, session);
      } catch { /* retry below */ }
      if (cancelled) return;
      if (found) { setDecision(found); setLookup('found'); return; }
      if (n + 1 >= LOOKUP_TRIES) { setLookup('missing'); return; }
      timer = setTimeout(() => { void attempt(n + 1); }, LOOKUP_EVERY_MS);
    };
    void attempt(0);
    return () => { cancelled = true; if (timer) clearTimeout(timer); };
  }, [call.id, client, session, attemptId]);

  const reason = sanitizeApprovalText(
    call.approvalPrompt ?? decision?.summary ?? decision?.headline ?? 'This action needs your okay before it runs.',
    REASON_MAX,
  );

  const action = exactActionText(call, decision, Number.MAX_SAFE_INTEGER);
  const long = action.length > ACTION_MAX;
  const target = isDesktopCall(call.name) ? approvalTargetApp(call.approvalPrompt) : null;

  // Armed only ARM_DELAY_MS after the panel shows, and again after its reason
  // or request changes. A ref mirrors it so a click that beats the re-render
  // is ignored too.
  const [armed, setArmed] = useState(false);
  const armedRef = useRef(false);
  useEffect(() => {
    armedRef.current = false;
    setArmed(false);
    if (lookup !== 'found') return undefined;
    const t = setTimeout(() => { armedRef.current = true; setArmed(true); }, ARM_DELAY_MS);
    return () => clearTimeout(t);
  }, [lookup, decision?.id, reason, action]);

  const answer = useCallback(async (kind: 'approve' | 'reject') => {
    if (!decision || !armedRef.current || inFlight.current || outcome) return false;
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
      if (call.id && useCommandCenter.getState().chatSessionId === session) markAnswered(call.id);
      return true;
    } catch {
      setError('That did not go through. Try again, or answer it in the Decision Inbox on Home.');
      inFlight.current = false;
      return false;
    }
  }, [client, decision, outcome, call.id, markAnswered]);

  const label: React.CSSProperties = { fontSize: textSize.micro, color: colors.textMuted, marginBottom: space.xs };
  const block: React.CSSProperties = {
    margin: 0, padding: `${space.sm}px ${space.md}px`, borderRadius: radius.sm,
    backgroundColor: colors.codeBg, color: colors.text, fontFamily: font.mono, fontSize: textSize.micro,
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
        <div data-testid="tool-approval-reason" style={{ fontSize: textSize.small, color: colors.text, whiteSpace: 'pre-wrap', wordBreak: 'break-word' }}>{reason}</div>
      </div>
      <div>
        {target && <div style={{ marginBottom: space.sm, fontSize: textSize.small }}>
          Target app <strong>{target}</strong>
        </div>}
        <div style={label}>{long && !expanded ? 'Action preview' : 'Exact action'}</div>
        <pre data-testid="tool-approval-action" style={block}>{long && !expanded ? exactActionText(call, decision) : action}</pre>
        {long && <Button type="button" colors={colors} size="small" variant="bare"
          aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>
          {expanded ? 'Show less' : 'Review full action'}
        </Button>}
      </div>
      {outcome ? (
        <div role="status" data-testid="tool-approval-outcome" style={{ fontSize: textSize.small, color: colors.textMuted }}>
          {outcome === 'denied'
            ? 'Denied. The agent is told it was refused.'
            : isDesktopCall(call.name)
              ? `Approved — click back to ${approvalTargetApp(call.approvalPrompt) ?? 'the app'} to continue.`
              : 'Approved. Continuing.'}
        </div>
      ) : lookup === 'missing' ? (
        <div role="status" data-testid="tool-approval-missing" style={{ fontSize: textSize.small, color: colors.textMuted }}>
          This request is not showing here yet. Check the Decision Inbox on Home.
          <div className="flex flex-wrap gap-2 mt-2">
            {session && call.id && <Button type="button" colors={colors} size="small" variant="ghost"
              onClick={() => { setLookup('searching'); retry(id => id + 1); }}>Check again</Button>}
            <Button type="button" colors={colors} size="small" variant="ghost" onClick={() => {
              if (!useCommandCenter.getState().openDecisionInbox()) setError('Home is unavailable in this workspace.');
            }}>Open Decision Inbox</Button>
          </div>
        </div>
      ) : (
        <div className="flex items-center gap-2">
          <Button
            colors={colors}
            variant="ghost"
            size="small"
            disabled={lookup !== 'found' || !armed}
            onClick={() => answer('approve')}
            data-testid="tool-approval-approve"
          >
            Approve
          </Button>
          <Button
            colors={colors}
            variant="ghost"
            size="small"
            disabled={lookup !== 'found' || !armed}
            onClick={() => answer('reject')}
            data-testid="tool-approval-deny"
          >
            Deny
          </Button>
          {lookup === 'searching' && <span style={{ fontSize: textSize.micro, color: colors.textDim }}>Finding the request…</span>}
        </div>
      )}
      {error && <div role="alert" data-testid="tool-approval-error" style={{ fontSize: textSize.small, color: colors.danger }}>{error}</div>}
    </div>
  );
}
