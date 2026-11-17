import { useEffect, useState } from 'react';
import { useCommandCenter } from '../../lib/store';
import { font, ease } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';

// Staged status copy so a long wait never reads as a crash (ruling
// 2026-07-28): the label escalates with elapsed time instead of sitting on
// three silent dots forever.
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
        {!reduceMotion && (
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
            {stageLabel(elapsed)}
          </span>
          <div className="flex gap-1 ml-1">
            {reduceMotion ? (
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
