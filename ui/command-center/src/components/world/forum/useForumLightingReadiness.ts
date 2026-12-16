import { useCallback, useState } from 'react';
import type { Appearance } from './bakedEnvironment';
import { worldMark } from './worldMarks';

type Readiness = { requested: Appearance; appearance: Appearance; applied: Appearance | null;
  skyReady: boolean; environmentReady: boolean; error: boolean; slow?: boolean; attempt: number };
/** `slow`: the sky texture was merely still loading when the wait ran out, so it may yet arrive (a failure that can heal). */
/** Selection is immediate; only the current request can acknowledge resources
 * and its first rendered frame. Stale load completions cannot change the scene. */
export function useForumLightingReadiness(requested: Appearance) {
  const [state, setState] = useState<Readiness>({ requested, appearance: requested,
    applied: null, skyReady: false, environmentReady: false, error: false, attempt: 0 });
  // Reset readiness in the same render as selection, including day→night→day.
  if (state.requested !== requested) setState({ ...state, requested, skyReady: false, environmentReady: false, error: false });
  const prepared = useCallback((next: Appearance) => { worldMark('sky'); setState(s => s.requested !== next ? s : {
    ...s, appearance: next, skyReady: true, error: false, slow: false, applied: s.environmentReady ? next : s.applied,
  }); }, []);
  const didApply = useCallback((next: Appearance) => { worldMark('environment'); setState(s => s.requested !== next ? s : {
    ...s, environmentReady: true, applied: s.skyReady ? next : s.applied,
  }); }, []);
  const failed = useCallback((next: Appearance, reason?: 'slow') => setState(s => s.requested !== next || (reason === 'slow' && s.error && !s.slow) ? s : {
    ...s, error: true, slow: reason === 'slow', appearance: s.applied ?? s.appearance,
  }), []);
  const retry = useCallback(() => setState(s => ({ ...s, error: false, slow: false, skyReady: false, environmentReady: false, attempt: s.attempt + 1 })), []);
  return { ...state, prepared, didApply, failed, retry,
    pending: !state.error && (!state.skyReady || !state.environmentReady || state.applied !== requested || state.appearance !== requested),
  };
}
