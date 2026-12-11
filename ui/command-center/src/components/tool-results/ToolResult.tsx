import { useState, useCallback, useId, type CSSProperties } from 'react';
import { FiChevronRight, FiChevronDown, FiCheck, FiX, FiCopy } from 'react-icons/fi';
import type { ToolCall } from '../../lib/store';
import { font, radius, space, textSize, alpha } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { SectionLabel } from '../common/Card';
import { Tooltip } from '../common/Tooltip';
import { useCommandCenter } from '../../lib/store';
import { toolLabel } from '../../lib/toolLabel';
import { ToolApprovalActions } from './ToolApprovalActions';
import { GmailSearchResult } from './GmailSearchResult';
import { GmailReadResult } from './GmailReadResult';
import { FileReadResult } from './FileReadResult';
import { BashOutputResult } from './BashOutputResult';
import { JsonResult } from './JsonResult';
import { ToolResultImages } from './ToolResultImages';
import { Expand } from '../common/Expand';
import { SurfaceSignal } from '../common/SurfaceSignal';
import { useSurfaceMotion } from '../common/useSurfaceMotion';

/** The id the motion layer knows a tool call by (one per call, stable across polls). */
export function toolActivityId(messageId: string, call: ToolCall, index: number): string {
  return `${messageId}:${call.id ?? index}`;
}

function parseResult(result: string | undefined): unknown {
  if (!result) return undefined;
  try {
    return JSON.parse(result);
  } catch {
    return result;
  }
}

function TypedResultBody({ name, data }: { name: string; data: unknown }) {
  const { colors } = useTheme();
  if (data === undefined || data === null) return null;

  if (name === 'gmail__search' || name === 'gmail_search') {
    const emails = Array.isArray(data) ? data : (data as Record<string, unknown>)?.emails;
    if (Array.isArray(emails)) return <GmailSearchResult emails={emails} />;
  }

  if (name === 'gmail__read' || name === 'gmail_read') {
    const obj = data as Record<string, unknown>;
    if (obj && (obj.subject || obj.body || obj.from)) {
      return <GmailReadResult subject={obj.subject as string} from={obj.from as string} to={obj.to as string} date={obj.date as string} body={obj.body as string} />;
    }
  }

  if (name === 'bash' || name === 'shell' || name === 'developer__shell' || name === 'run_command') {
    const obj = data as Record<string, unknown>;
    if (typeof data === 'string') return <BashOutputResult stdout={data} />;
    if (obj && (obj.stdout !== undefined || obj.stderr !== undefined || obj.output !== undefined)) {
      return <BashOutputResult stdout={(obj.stdout || obj.output) as string} stderr={obj.stderr as string} exitCode={obj.exit_code as number ?? obj.exitCode as number} />;
    }
  }

  if (name === 'file_read' || name === 'read_file' || name === 'read_attachment' || name === 'attachment_read') {
    const obj = data as Record<string, unknown>;
    if (typeof data === 'string') return <FileReadResult content={data} />;
    if (obj && (obj.content !== undefined || obj.filename !== undefined)) {
      return <FileReadResult filename={obj.filename as string} content={obj.content as string} truncated={obj.truncated as boolean} />;
    }
  }

  if (typeof data === 'object') return <JsonResult data={data} />;

  return (
    <pre
      className="rounded p-2 text-pa-micro overflow-x-auto max-h-[150px] overflow-y-auto whitespace-pre-wrap"
      style={{ fontFamily: font.mono, backgroundColor: colors.codeBg, color: colors.text }}
    >
      {String(data)}
    </pre>
  );
}

export function ToolResult({ call, activityId }: { call: ToolCall; activityId?: string }) {
  const { colors } = useTheme();
  // Start and finish are signalled by the motion layer (fed from MessageList
  // when a call really starts or gets its result); a call loaded from history
  // never animates.
  const signalRef = useSurfaceMotion(`tool:${activityId ?? 'none'}`, t => activityId !== undefined && t.source === 'tools' && t.id === activityId);
  const bodyId = useId();
  const [expanded, setExpanded] = useState(false);
  const [copied, setCopied] = useState(false);
  const hasResult = call.result !== undefined;
  // "Running" is claimed only for a call that arrived on the live stream of the
  // turn in flight (`live`). A call from history with no result says nothing,
  // and one parked for the owner's approval says so in words that stay true after the owner answers (the stream carries no "approved" signal, so it never claims Running or Waiting).
  const streaming = useCommandCenter(s => !!s.isStreaming);
  const liveCall = !hasResult && streaming && call.live === true && activityId !== undefined;
  const awaiting = liveCall && call.awaitingApproval === true;
  const running = liveCall && !awaiting;
  const success = call.success !== false;
  const parsedResult = parseResult(call.result);

  const handleCopyRaw = useCallback(() => {
    const raw = call.result || JSON.stringify(call.arguments, null, 2);
    navigator.clipboard.writeText(raw).then(() => {
      setCopied(true);
      setTimeout(() => setCopied(false), 2000);
    });
  }, [call]);

  return (
    <div
      ref={signalRef as (el: HTMLDivElement | null) => void}
      data-testid="tool-call"
      data-tool-state={hasResult ? (success ? 'done' : 'failed') : awaiting ? 'awaiting-approval' : running ? 'running' : 'unknown'}
      className="mt-1.5 rounded-lg"
      style={{ position: 'relative', backgroundColor: colors.surface, border: `1px solid ${colors.border}` }}
    >
      {activityId !== undefined && <SurfaceSignal radius={`${radius.lg}px`} />}
      {/* A disclosure toggle, not an action: it opens the result body below and
          there is nothing to await, so the pending floor and the success tick
          are both the wrong signal. It takes the shared `.pa-btn` interaction
          rules directly and keeps the aria pairing that describes it. The
          hover fill follows the card's own rounding so it cannot poke out of
          the corners. */}
      <button
        type="button"
        className="pa-btn"
        aria-expanded={expanded}
        aria-controls={bodyId}
        onClick={() => setExpanded(!expanded)}
        style={{
          '--pa-btn-bg': 'transparent',
          '--pa-btn-bg-hover': colors.surfaceHi,
          // C9: the header row's padding from the space scale (was '6px 12px'
          // by hand), its label size from the micro role.
          '--pa-btn-pad': `${space.sm}px ${space.xl}px`,
          '--pa-btn-radius': expanded
            ? `${radius.md}px ${radius.md}px 0 0`
            : `${radius.md}px`,
          display: 'flex', width: '100%', justifyContent: 'flex-start',
          textAlign: 'left', gap: space.md, borderWidth: 0, flexWrap: 'wrap',
          fontFamily: font.mono, fontSize: textSize.micro,
        } as CSSProperties}
      >
        {expanded
          ? <FiChevronDown size={12} style={{ color: colors.textMuted, flexShrink: 0 }} />
          : <FiChevronRight size={12} style={{ color: colors.textMuted, flexShrink: 0 }} />}
        {/* R3: the badge reads as a plain-English label (toolLabel), never the
            wire identifier — `card_create`, `gmail__search` — which is
            internal jargon in user-facing copy. The raw name is not lost: it
            is on hover here, and repeated as a line in the expanded detail
            below for anyone who needs to quote it. */}
        <Tooltip content={call.name}>
          <span
            className="rounded px-1.5 py-0.5 text-pa-micro shrink-0"
            style={{ backgroundColor: alpha(colors.cyan, 0.102), color: colors.accentText }}
          >
            {toolLabel(call.name, call.arguments)}
          </span>
        </Tooltip>
        <span className="flex-1" />
        <span data-live-state style={{ display: 'inline-flex', alignItems: 'center', gap: space.xs, flexShrink: 0, whiteSpace: 'nowrap' }}>
          {hasResult ? (
            success
              ? <FiCheck size={11} className="shrink-0" aria-label="Done" style={{ color: colors.success }} />
              : <FiX size={11} className="shrink-0" aria-label="Failed" style={{ color: colors.danger }} />
          ) : awaiting ? (
            <span className="text-pa-micro" style={{ color: colors.textMuted }}>Approval requested</span>
          ) : running ? (
            <>
              <span data-live-dot aria-hidden style={{ width: 6, height: 6, borderRadius: radius.pill, background: colors.cyan, display: 'inline-block' }} />
              <span className="text-pa-micro" style={{ color: colors.textMuted }}>Running</span>
            </>
          ) : null}
        </span>
      </button>

      {awaiting && <ToolApprovalActions call={call} />}

      {call.images && call.images.length > 0 && (
        <ToolResultImages images={call.images} alt={`Image from ${toolLabel(call.name)}`} />
      )}

      <Expand open={expanded}>
<div id={bodyId} className="px-3 py-2 space-y-2" style={{ borderTop: `1px solid ${colors.border}` }}>
          {/* The raw identifier, for anyone who needs to quote it back (a bug
              report, a skill they're editing) — demoted to mono/dim detail
              rather than the headline the badge above already renamed. */}
          <div className="text-pa-micro" style={{ fontFamily: font.mono, color: colors.textDim }}>{call.name}</div>
          <div className="flex items-center justify-between">
            {/* C9: a section label (title case, the label role), not a 9px
                uppercase mono run. */}
            <SectionLabel>Result</SectionLabel>
            {/* C9: a sized control — small, 20px with an 11px label and a
                24px hit area — instead of an unsized 9px-label button with
                no padding (about 13px tall). */}
            <Button
              colors={colors}
              variant="bare"
              size="small"
              flashSuccess={false}
              onClick={handleCopyRaw}
              style={{
                '--pa-btn-fg': colors.textMuted,
                '--pa-btn-fg-hover': colors.text,
                '--pa-btn-bg-hover': colors.fillHover,
                fontFamily: font.mono,
                gap: space.xs,
              } as CSSProperties}
            >
              {copied ? <><FiCheck size={textSize.micro} style={{ color: colors.successText }} /> Copied</> : <><FiCopy size={textSize.micro} /> Raw JSON</>}
            </Button>
          </div>

          {hasResult ? (
            <TypedResultBody name={call.name} data={parsedResult} />
          ) : (
            <div className="text-pa-caption1 italic" style={{ fontFamily: font.mono, color: colors.textMuted }}>Pending...</div>
          )}
        </div>
</Expand>
    </div>
  );
}
