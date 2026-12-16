import { Component, useEffect, useRef, type ReactNode } from 'react';
import { useFrame, useThree } from '@react-three/fiber';
import './forumCover.css';
import { programGateOf } from './ForumProgramGate';
import { Button } from '../../common/Button';
import { radius, space, textSize } from '../../../styles/tokens';
import { useTheme } from '../../../styles/useTheme';

export type ForumStageState = 'loading' | 'ready' | 'slow' | 'failed';
export const WORLD_READY_BUDGET_MS = 5000;
/** A World asset request that has not settled by now is failed (and cancelled on Retry), so a hung request cannot leave the scene waiting forever. */
/** An incomplete scene is shown anyway (with its notice and Retry) after this long. */
export const WORLD_REVEAL_DEADLINE_MS = 60_000;
export const WORLD_ASSET_DEADLINE_MS = 20_000;

/** Outside Canvas/Suspense, so errors and suspended assets cannot hide recovery. */
export class ForumStageBoundary extends Component<{
  children: ReactNode; onFailure: () => void;
}, { failed: boolean }> {
  state = { failed: false };
  static getDerivedStateFromError() { return { failed: true }; }
  componentDidCatch() { this.props.onFailure(); }
  render() { return this.state.failed ? null : this.props.children; }
}

/** A committed Canvas is not readiness: wait for its first active frame. */
export function ForumStageReady({ active, onReady, onFailure, onRestored }: {
  active: boolean; onReady: () => void; onFailure: () => void; onRestored?: () => void;
}) {
  const reported = useRef(false);
  const canvas = useThree(state => state.gl.domElement);
  useFrame(() => {
    if (!active || reported.current) return;
    reported.current = true;
    onReady();
  });
  useEffect(() => {
    const lost = (event: Event) => { event.preventDefault(); reported.current = true; onFailure(); };
    const restored = () => { onRestored?.(); };
    canvas.addEventListener('webglcontextlost', lost);
    canvas.addEventListener('webglcontextrestored', restored);
    return () => { canvas.removeEventListener('webglcontextlost', lost); canvas.removeEventListener('webglcontextrestored', restored); };
  }, [canvas, onFailure, onRestored]);
  return null;
}

/** Counts rendered frames once the scene is complete, so the reveal happens on a frame that already
 * shows everything (a committed scene is not yet a painted one). */
export function ForumRevealReady({ active, frames = 3, onReady }: { active: boolean; frames?: number; onReady: (info: { skipped: number }) => void }) {
  const seen = useRef(0);
  const last = useRef(-1);
  const gl = useThree(state => state.gl);
  useFrame(() => {
    // Count only draws of the main scene that reached the renderer: a held-back frame, and the post passes
    // that still run while it is held, do not count. (A renderer without the gate counts every frame.)
    const gate = programGateOf(gl);
    const drawn = gate ? gate.mainDraws : -1;
    const advanced = !gate || drawn !== last.current; last.current = drawn;
    if (!active) { seen.current = 0; return; }
    if (advanced && ++seen.current === frames) onReady({ skipped: gate?.skipped ?? 0 });
  });
  return null;
}

export function ForumStageStatus({ state, onRetry }: { state: ForumStageState; onRetry: () => void }) {
  const { colors } = useTheme();
  if (state === 'ready') return null;
  const recovery = state === 'slow' || state === 'failed';
  return <div style={{ position: 'absolute', inset: 0, display: 'grid', placeItems: 'center', pointerEvents: 'none' }} className="forum-stage-status">
    <div role={state === 'failed' ? 'alert' : 'status'} style={{
      padding: space.lg, margin: space.lg, borderRadius: radius.md,
      background: colors.surface, color: colors.text, fontSize: textSize.body,
    }}>
      <p>{state === 'failed' ? 'World could not start.' : state === 'slow' ? 'World is taking longer to load.' : 'Loading World…'}</p>
      <p style={{ color: colors.textMuted }}>{state === 'failed' ? 'The controls and the rest of the app still work.' : 'You can use the controls or navigate elsewhere while it loads.'}</p>
      {recovery && <Button size="legacy" colors={colors} flashSuccess={false} style={{ pointerEvents: 'auto' }} onClick={onRetry}>Retry World</Button>}
    </div>
  </div>;
}
