/**
 * The two-step stepper: tracking → before-reading → change → verdict.
 *
 * Shown on the card face and in the Tracking rail of a two-step action
 * (`growth::two_step`). The stops say where the action has got to; the
 * caption says what is happening now — events arriving so far, days to go,
 * the sample against the plan's minimum — and what comes next. Every figure is
 * the server's.
 */

import type { CSSProperties } from 'react';
import { space, textSize } from '../../styles/tokens';
import type { ThemeColors } from '../../styles/tokens';
import type { ActionIdentity } from './growTypes';
import { growLabel } from './growChrome';
import { TWO_STEP_STOPS, stopStates, twoStepCaption, twoStepStage, type StopState } from './twoStep';

export function TwoStepStepper({ identity, colors }: { identity: ActionIdentity; colors: ThemeColors }) {
  const stage = twoStepStage(identity);
  const two = identity.tracking?.twoStep;
  if (!stage || !two) return null;
  const states = stopStates(stage);
  const metric = identity.tracking?.metric ?? identity.targetMetric ?? '';

  const tint = (state: StopState): string => {
    switch (state) {
      case 'done': return colors.success;
      case 'current': return colors.text;
      case 'failed': return colors.warning ?? colors.textMuted;
      default: return colors.textDim;
    }
  };
  const dot = (state: StopState): CSSProperties => ({
    display: 'inline-block', width: 8, height: 8, borderRadius: '50%', flexShrink: 0,
    border: `1px solid ${tint(state)}`,
    background: state === 'done' || state === 'current' ? tint(state) : 'transparent',
  });

  return (
    <div
      data-testid="two-step"
      data-stage={stage}
      style={{ display: 'flex', flexDirection: 'column', gap: space.xs, marginBottom: space.sm }}
    >
      <ol
        aria-label="Measure first, then change"
        style={{
          display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: space.md,
          listStyle: 'none', margin: 0, padding: 0,
        }}
      >
        {TWO_STEP_STOPS.map((label, i) => (
          <li
            key={label}
            data-state={states[i]}
            aria-current={states[i] === 'current' ? 'step' : undefined}
            style={{ display: 'inline-flex', alignItems: 'center', gap: space.xs }}
          >
            <span aria-hidden="true" style={dot(states[i])} />
            <span style={{ ...growLabel(colors, tint(states[i])) }}>{label}</span>
          </li>
        ))}
      </ol>
      <span
        data-testid="two-step-caption"
        style={{ fontSize: textSize.micro, color: colors.textMuted, lineHeight: 1.5 }}
      >
        {twoStepCaption(stage, two, metric)}
      </span>
    </div>
  );
}
