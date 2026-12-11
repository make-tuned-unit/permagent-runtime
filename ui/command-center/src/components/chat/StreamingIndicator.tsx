import { useEffect, useState } from 'react';
import { useCommandCenter } from '../../lib/store';
import { font, ease } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { isDesktopCall } from '../tool-results/ToolApprovalActions';

// Staged status copy so a long wait never reads as a crash (ruling
// 2026-07-28): the label escalates with elapsed time instead of sitting on
// three silent dots forever.
/** Copy while the turn is parked on the owner. Never "not stuck": it IS stuck,
 *  on the owner, and says what to do. */
export const WAITING_FOR_OWNER_LABEL = 'Waiting for you — approve or deny above';
/** After Approve on a desktop call: the owner may need to switch back. */
export const CONTINUING_DESKTOP_LABEL = 'Continuing — switch back to the app';

function stageLabel(elapsed: number): string {
  if (elapsed < 6) return 'Thinking';
  if (elapsed < 18) return 'Still thinking — working through it';
  if (elapsed < 45) return 'Working on it — this can involve tools';
  return 'Still working — a longer task, not stuck';
}

export function StreamingIndicator() {
  const { colors, reduceMotion } = useTheme();
  const agentName = useCommandCenter(s => s.agentName);
  const [elapsed, setElapsed] = useState(0);
  // A live call parked for the owner's approval: the turn is blocked on them.
  const parkedCalls = (st: { chatMessages: Array<{ tool_calls?: Array<{ live?: boolean; awaitingApproval?: boolean; result?: string; approvalAnswered?: boolean; name: string }> }> }) =>
    st.chatMessages.flatMap(m => m.tool_calls ?? []).filter(c => c.live === true && c.awaitingApproval === true && c.result === undefined);
  // Waiting on the owner only until they answer; once answered the turn is
  // working again (and a desktop call may be waiting for them to switch back).
  // Primitive selectors: a fresh array per call would loop the store.
  const waitingForOwner = useCommandCenter(s => parkedCalls(s).some(c => c.approvalAnswered !== true));
  const continuingDesktop = useCommandCenter(s => {
    const p = parkedCalls(s);
    return !p.some(c => c.approvalAnswered !== true) && p.some(c => isDesktopCall(c.name));
  });

  useEffect(() => {
    const started = Date.now();
    const t = setInterval(() => setElapsed((Date.now() - started) / 1000), 1000);
    return () => clearInterval(t);
  }, []);

  return (
    <div className="flex justify-start">
      <div
        className="rounded-xl px-3.5 py-2.5 relative overflow-hidden"
        style={{ backgroundColor: colors.surface, boxShadow: colors.cardShadow }}
      >
        {!reduceMotion && !waitingForOwner && (
          <div
            className="absolute inset-0 opacity-[0.08]"
            style={{
              background: colors.ribbonGradient,
              animation: `shimmer 2s ${ease.inOut} infinite`,
              backgroundSize: '200% 100%',
            }}
          />
        )}
        <div className="flex items-center gap-1.5 relative">
          <span
            className="text-pa-micro"
            style={{ fontFamily: font.display, fontWeight: 600, color: colors.textMuted }}
          >
            {agentName}
          </span>
          <span className="text-pa-micro" style={{ fontFamily: font.body, color: colors.textDim }}>
            {waitingForOwner ? WAITING_FOR_OWNER_LABEL : continuingDesktop ? CONTINUING_DESKTOP_LABEL : stageLabel(elapsed)}
          </span>
          <div className="flex gap-1 ml-1">
            {waitingForOwner ? (
              // Blocked on the owner, not busy: nothing moves.
              <span data-testid="streaming-dots-waiting" className="flex gap-1">
                {[0, 1, 2].map(i => (
                  <span key={i} className="h-1.5 w-1.5 rounded-full" style={{ backgroundColor: colors.textDim }} />
                ))}
              </span>
            ) : reduceMotion ? (
              // C6: under Reduce Motion the dots stop bouncing but keep
              // breathing in place (opacity only) — a busy indicator that
              // freezes reads as stuck (HIG: keep progress indicators moving).
              <span data-testid="streaming-dots-reduced" className="flex gap-1">
                {[0, 200, 400].map(delay => (
                  <span key={delay} className="h-1.5 w-1.5 rounded-full pa-agent-pulse" style={{ backgroundColor: colors.cyan, animationDelay: `${delay}ms` }} />
                ))}
              </span>
            ) : (
              <>
                <span className="h-1.5 w-1.5 rounded-full animate-bounce" style={{ backgroundColor: colors.cyan, animationDelay: '0ms' }} />
                <span className="h-1.5 w-1.5 rounded-full animate-bounce" style={{ backgroundColor: colors.cyan, animationDelay: '150ms' }} />
                <span className="h-1.5 w-1.5 rounded-full animate-bounce" style={{ backgroundColor: colors.cyan, animationDelay: '300ms' }} />
              </>
            )}
          </div>
        </div>
      </div>
      <style>{`
        @keyframes shimmer {
          0% { background-position: -200% 0; }
          100% { background-position: 200% 0; }
        }
      `}</style>
    </div>
  );
}
