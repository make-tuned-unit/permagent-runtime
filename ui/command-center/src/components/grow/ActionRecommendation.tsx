/**
 * What an action rests on and how it will be judged — the recommendation
 * schema (investigation §7.4) as a card shows it.
 *
 * Inside the card's details: the diagnosis findings it cites (by title, with
 * their figures, the `D-*` key kept as a small reference), the research plays
 * it follows with their evidence grades and source links, the measurement
 * plan (metric, baseline from the diagnosis, target, guardrail, whether this
 * traffic can show it), the events it needs and which already arrive, the
 * Council's dissent, and — on the quick-wins card — the small fixes it
 * batches. Every section renders only when the action has it: a card minted
 * before phase 3 shows none of them rather than empty headings.
 */

import type { CSSProperties, ReactNode } from 'react';
import { font, space, textSize } from '../../styles/tokens';
import type { ThemeColors } from '../../styles/tokens';
import { LINK_CLASS, growLabel } from './growChrome';
import type { GrowthAction } from './growTypes';
import {
  bucketLabel, detectabilityLine, guardrailLine, instrumentationLine, planSummary,
} from './recommendationFormat';

function Section({ title, colors, children, testId }: {
  title: string; colors: ThemeColors; children: ReactNode; testId?: string;
}) {
  return (
    <div data-testid={testId} style={{ marginTop: space.md }}>
      <div style={{ ...growLabel(colors), marginBottom: space.xs }}>{title}</div>
      {children}
    </div>
  );
}

export function ActionRecommendation({ action, colors }: { action: GrowthAction; colors: ThemeColors }) {
  const line: CSSProperties = { fontSize: textSize.micro, color: colors.textMuted, lineHeight: 1.5 };
  const mono: CSSProperties = { fontFamily: font.mono, color: colors.textDim };
  const refs = action.evidenceRefs ?? [];
  const plays = action.playbookRefs ?? [];
  const plan = action.measurementPlan ?? null;
  const events = action.instrumentation ?? [];
  const dissent = action.council?.dissent ?? [];
  const wins = action.quickWins ?? [];
  const flags = action.flags ?? [];

  return (
    <div data-testid="action-recommendation">
      {(action.hypothesis || action.whyItMoves) && (
        <Section title="Why this moves the needle" colors={colors}>
          {action.hypothesis && <div style={line}>{action.hypothesis}</div>}
          {action.whyItMoves && <div style={{ ...line, color: colors.textDim }}>{action.whyItMoves}</div>}
        </Section>
      )}

      {refs.length > 0 && (
        <Section title="Rests on" colors={colors} testId="action-evidence-refs">
          {refs.map((ref) => (
            <div key={ref.key} style={line}>
              <span style={{ color: colors.text }}>{ref.title}</span>
              {ref.detail && <> — {ref.detail}</>}
              {' '}<span style={mono}>[{ref.key}]</span>
            </div>
          ))}
        </Section>
      )}

      {plays.length > 0 && (
        <Section title="Research it follows" colors={colors} testId="action-playbook-refs">
          {plays.map((play) => (
            <div key={play.id} style={{ ...line, marginBottom: space.xs }}>
              <span style={{ color: colors.text }}>{play.title || play.id}</span>
              {' '}<span style={mono}>{play.id}{play.grade ? ` · grade ${play.grade}` : ''}</span>
              {play.claim && <div style={{ color: colors.textDim }}>{play.claim}</div>}
              {play.sources.length > 0 && (
                <div style={{ display: 'flex', flexWrap: 'wrap', gap: space.md }}>
                  {play.sources.map((src) => src.url ? (
                    <a
                      key={src.key}
                      className={LINK_CLASS}
                      href={src.url}
                      target="_blank"
                      rel="noopener noreferrer"
                      style={{ color: colors.cyan }}
                    >{src.title}</a>
                  ) : (
                    <span key={src.key} style={{ color: colors.textDim }}>{src.title}</span>
                  ))}
                </div>
              )}
            </div>
          ))}
        </Section>
      )}

      {plan && (
        <Section title="How it will be measured" colors={colors} testId="action-measurement-plan">
          <div style={line}>{planSummary(plan)}</div>
          {guardrailLine(plan) && <div style={line}>{guardrailLine(plan)}</div>}
          {detectabilityLine(plan) && (
            <div style={{ ...line, color: plan.likelyInconclusive ? colors.warning : colors.textMuted }}>
              {detectabilityLine(plan)}
            </div>
          )}
          {plan.notes.map((note, i) => (
            <div key={i} style={{ ...line, color: colors.textDim }}>{note}</div>
          ))}
        </Section>
      )}

      {events.length > 0 && (
        <Section title="Tracking it needs" colors={colors} testId="action-instrumentation">
          {events.map((item) => (
            <div key={item.event} style={{ ...line, color: item.collected ? colors.textDim : colors.textMuted }}>
              <span style={{ fontFamily: font.mono }}>{instrumentationLine(item)}</span>
            </div>
          ))}
          {events.some((item) => !item.collected) && (
            <div style={{ ...line, color: colors.textDim }}>
              The prompt below adds the missing events, so the change and its measurement ship together.
            </div>
          )}
        </Section>
      )}

      {dissent.length > 0 && (
        <Section title="Dissent on the Council" colors={colors} testId="action-council-dissent">
          {dissent.map((d, i) => (
            <div key={i} style={line}>
              <span style={mono}>{d.model}</span>: {d.claim}
            </div>
          ))}
        </Section>
      )}

      {wins.length > 0 && (
        <Section title={`The ${wins.length} quick wins`} colors={colors} testId="action-quick-wins">
          <ol style={{ margin: 0, paddingLeft: space.xxxl }}>
            {wins.map((win, i) => (
              <li key={i} style={line}>
                <span style={{ color: colors.text }}>{win.title}</span>
                {bucketLabel(win.bucket) && <span style={mono}> · {bucketLabel(win.bucket)}</span>}
                <div style={{ color: colors.textDim }}>{win.change}</div>
              </li>
            ))}
          </ol>
        </Section>
      )}

      {flags.length > 0 && (
        <Section title="Checked by Grow" colors={colors}>
          {flags.map((flag, i) => (
            <div key={i} style={{ ...line, color: colors.textDim }}>{flag}</div>
          ))}
        </Section>
      )}
    </div>
  );
}
