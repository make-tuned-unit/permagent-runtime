import { createContext, useCallback, useContext, useEffect, useMemo, useState, type ReactNode } from 'react';
import { FiEye } from 'react-icons/fi';
import { apiFetch } from '../../lib/api';
import { browserHasNavigation, mayShowMobileRequest } from '../../lib/browserNavigationRequest';
import { layoutHasTool, navigateToTool, useCommandCenter } from '../../lib/store';
import { requestProjectLens } from '../../lib/appNavigationRequests';
import { font, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { Tooltip } from '../common/Tooltip';

type FollowMode = 'off' | 'watching' | 'paused';
type FollowTarget = Pick<RequestState, 'id' | 'status'> & { reveal: boolean };
type Control = {
  mode: FollowMode;
  change: (mode: FollowMode) => void;
  target?: FollowTarget;
  publish: (item?: RequestState, reveal?: boolean) => void;
};
const FollowContext = createContext<Control | null>(null);

// Window-local and opt-in. Reloading, switching users or entering setup
// never re-arms automatic navigation from a previous window or account.
export function HenryFollowProvider({ enabled, children }: { enabled: boolean; children: ReactNode }) {
  const [mode, change] = useState<FollowMode>('off');
  const [target, setTarget] = useState<FollowTarget>();
  const publish = useCallback((item?: RequestState, reveal = false) => {
    setTarget(previous => {
      if (!item) return undefined;
      const { id, status } = item;
      return previous?.id === id && previous.status === status && previous.reveal === reveal
        ? previous : { id, status, reveal };
    });
  }, []);
  useEffect(() => { if (!enabled) change('off'); }, [enabled]);
  const value = useMemo(
    () => (enabled ? { mode, change, target, publish } : null),
    [enabled, mode, target, publish],
  );
  return <FollowContext.Provider value={value}>
    {children}
  </FollowContext.Provider>;
}

export function useFollowTarget() {
  const control = useContext(FollowContext);
  return control?.mode === 'watching' ? control.target : undefined;
}

export function FollowHenryButton() {
  const control = useContext(FollowContext);
  const { colors } = useTheme();
  const name = useCommandCenter(s => s.agentName?.trim()) || 'your agent';
  if (!control || control.mode !== 'off') return null;
  return <Tooltip content="Show new phone and watch requests here. Click, scroll or press a key to pause.">
    <Button colors={colors} variant="ghost" size="regular" flashSuccess={false}
    aria-label={`Follow ${name}`} onClick={() => control.change('watching')}>
    <FiEye size={14} aria-hidden="true" /><span>Follow</span>
    </Button>
  </Tooltip>;
}

interface RequestState {
  id: string;
  source: 'phone' | 'watch';
  status: 'pending' | 'running' | 'completed' | 'failed' | 'stopped';
  phase: string;
  project: string | null;
  project_id: string | null;
  note_id: string | null;
  goal_id: string | null;
  browser: boolean;
  created: boolean;
  report: boolean;
}

function validId(value: unknown): value is string {
  return typeof value === 'string' && /^[0-9a-zA-Z_-]{1,128}$/.test(value);
}

function readSnapshot(data: { items: RequestState[] }): RequestState[] {
  if (!Array.isArray(data?.items) || data.items.length > 8 ||
    data.items.some(b => !validId(b?.id) || !['phone', 'watch'].includes(b.source) ||
      !['pending', 'running', 'completed', 'failed', 'stopped'].includes(b.status) ||
      typeof b.phase !== 'string' || !b.phase || (b.project !== null && typeof b.project !== 'string') ||
      [b.project_id, b.note_id, b.goal_id].some(id => id !== null && !validId(id)) ||
      [b.browser, b.created, b.report].some(flag => typeof flag !== 'boolean')) ||
    new Set(data.items.map(b => b.id)).size !== data.items.length) throw new Error('Invalid follow state');
  return data.items;
}

function version(item: RequestState) {
  return [item.status, item.project_id, item.goal_id, item.note_id, item.phase].join('/');
}

// A new subscription establishes a baseline. Old receipts can never open
// windows on mount or resume. The list is oldest first, as on Home.
export function nextRequest(previous: RequestState[] | null, items: RequestState[]) {
  const active = [...items].reverse();
  const changed = active.filter(item => previous
    ? !previous.some(prior => prior.id === item.id && version(prior) === version(item))
    : item.status === 'pending' || item.status === 'running');
  return changed.find(item => item.status === 'running') ??
    changed.find(item => item.status === 'pending') ?? changed[0];
}

function canNavigate() {
  return mayShowMobileRequest(useCommandCenter.getState(), document);
}

// Home has its own scroll pane. Measure the heading after React has rendered
// the matching request. A tall report may run below the fold without moving
// a heading the user can already see.
export function revealFollowHeading(heading: HTMLElement) {
  if (!canNavigate() || browserHasNavigation(useCommandCenter.getState())) return;
  const rect = heading.getBoundingClientRect();
  let top = 0;
  let bottom = window.innerHeight;
  for (let parent = heading.parentElement; parent; parent = parent.parentElement) {
    if (parent.scrollHeight <= parent.clientHeight || getComputedStyle(parent).overflowY === 'visible') continue;
    const clip = parent.getBoundingClientRect();
    top = Math.max(top, clip.top);
    bottom = Math.min(bottom, clip.bottom);
  }
  if (rect.top < top || rect.bottom > bottom) {
    heading.scrollIntoView?.({ block: 'nearest', inline: 'nearest' });
  }
}

// Only reveal known objects, without sending an app command or replying to
// a decision. A successful navigation is not proof of any work.
export function revealRequest(item: RequestState) {
  const state = useCommandCenter.getState();
  if (!canNavigate() || browserHasNavigation(state)) return false;
  if (item.status === 'running' && item.browser) return true; // The measured browser bridge owns the tab.
  if (item.status === 'completed' && item.project_id && (item.goal_id || !item.report)) {
    if (!state.workspaces.some(w => layoutHasTool(w.layoutJson, 'projects'))) return false;
    if (item.goal_id) {
      state.openCardOnBoard(item.project_id, item.goal_id);
      return true;
    }
    if (item.note_id) {
      state.focusProjectNote(item.project_id, item.note_id);
      return true;
    }
    if (item.created) {
      state.setPendingProjectNavigation(item.project_id);
      requestProjectLens(item.project_id, 'overview');
      return navigateToTool('projects');
    }
  }
  const current = state.workspaces.find(w => w.id === state.activeWorkspaceId);
  return (current && layoutHasTool(current.layoutJson, 'dashboard')) || navigateToTool('dashboard');
}

function useLiveRequest(control: Control | null) {
  const [message, setMessage] = useState('Waiting for a phone or watch request');
  const [project, setProject] = useState<string>();
  const mode = control?.mode;
  const change = control?.change;
  const publish = control?.publish;
  useEffect(() => {
    if (!change || !publish || mode !== 'watching') return;
    let watching = true;
    let previous: RequestState[] | null = null;
    let latest: RequestState | undefined;
    let next: RequestState | undefined;
    let revealAfter = 0;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let request: AbortController | undefined;
    const cancel = () => {
      watching = false;
      clearTimeout(timer);
      request?.abort();
    };
    const pause = (event?: Event) => {
      if (event?.target instanceof Element && event.target.closest('[data-follow-controls]')) return;
      cancel();
      change('paused');
    };
    const hide = () => { if (document.visibilityState !== 'visible') pause(); };
    const poll = async () => {
      if (!watching) return;
      if (!canNavigate()) { pause(); return; }
      request = new AbortController();
      const timeout = setTimeout(() => request?.abort(), 4_000);
      let delay = 1_500;
      try {
        const data = await apiFetch<{ items: RequestState[] }>('/api/voice/follow', {
          cache: 'no-store', signal: request.signal,
        });
        if (!watching || request.signal.aborted) return;
        const items = readSnapshot(data);
        if (!canNavigate()) { pause(); return; }
        const changed = nextRequest(previous, items);
        previous = items;
        if (changed) {
          next = latest = changed;
          // Keep a just-measured page visible briefly. Re-read the current
          // request before returning to Home. Never schedule a stale hop.
          revealAfter = Date.now() + (changed.browser && !changed.goal_id &&
            (changed.status === 'completed' || changed.status === 'failed') ? 3_000 : 0);
        }
        if (latest && !items.some(item => item.id === latest?.id)) {
          latest = next = undefined;
        }
        if (latest) {
          setProject(latest.project ?? 'All active projects');
          setMessage(latest.phase);
        } else {
          setProject(undefined);
          setMessage('Waiting for a phone or watch request');
        }
        if (next && Date.now() >= revealAfter &&
          !browserHasNavigation(useCommandCenter.getState())) {
          const stillCurrent = items.find(item => item.id === next?.id && version(item) === version(next));
          if (stillCurrent && !revealRequest(stillCurrent)) setMessage('Open Home to see this request');
          next = undefined;
        }
        if (latest?.status === 'running' || next) delay = 700;
        // Even while the browser owns focus, Home must describe the same
        // request as the bar. Scroll only once that handoff has finished.
        publish(latest, !next && !(latest?.browser && latest.status === 'running'));
      } catch {
        if (!watching) return;
        previous = null;
        latest = next = undefined;
        publish();
        setProject(undefined);
        setMessage('Reconnecting to the Mac hub…');
        delay = 5_000;
      } finally {
        clearTimeout(timeout);
        if (watching) timer = setTimeout(() => void poll(), delay);
      }
    };
    window.addEventListener('pointerdown', pause, true);
    window.addEventListener('click', pause, true);
    window.addEventListener('keydown', pause, true);
    window.addEventListener('wheel', pause, { capture: true, passive: true });
    document.addEventListener('visibilitychange', hide);
    void poll();
    return () => {
      cancel();
      publish();
      window.removeEventListener('pointerdown', pause, true);
      window.removeEventListener('click', pause, true);
      window.removeEventListener('keydown', pause, true);
      window.removeEventListener('wheel', pause, true);
      document.removeEventListener('visibilitychange', hide);
      setProject(undefined);
      setMessage('Waiting for a phone or watch request');
    };
  }, [mode, change, publish]);
  return { message, project };
}

export function FollowHenryBar() {
  const control = useContext(FollowContext);
  const { colors } = useTheme();
  const name = useCommandCenter(s => s.agentName?.trim()) || 'your agent';
  const { message, project } = useLiveRequest(control);
  if (!control || control.mode === 'off') return null;
  const paused = control.mode === 'paused';
  return (
    <div data-follow-controls={control.mode} style={{
      display: 'flex', flex: 'none', gap: space.md, alignItems: 'center', minWidth: 0,
      padding: `${space.sm}px ${space.lg}px`, fontSize: textSize.caption, fontFamily: font.body,
      color: colors.textMuted, background: colors.surface, borderBottom: `1px solid ${colors.border}`,
    }}>
      <FiEye size={15} aria-hidden="true" style={{ color: paused ? colors.textMuted : colors.accentText, flex: 'none' }} />
      <div role="status" aria-live="polite" style={{ flex: 1, minWidth: 0, textOverflow: 'ellipsis', whiteSpace: 'nowrap', overflow: 'hidden' }}>
        <strong style={{ color: colors.text }}>{paused ? 'Following paused' : <>Following <bdi>{name}</bdi></>}</strong>
        {paused ? ' · Work continues' : <>{project && <> · <bdi>{project}</bdi></>} · {message}</>}
      </div>
      <Button colors={colors} size="small" variant="ghost" flashSuccess={false}
        onClick={() => control.change(paused ? 'watching' : 'paused')}>{paused ? 'Resume' : 'Pause'}</Button>
      <Button colors={colors} size="small" variant="ghost" flashSuccess={false}
        aria-label="Stop following" onClick={() => control.change('off')}>Done</Button>
    </div>
  );
}
