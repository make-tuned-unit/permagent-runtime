/**
 * Replay honesty for the /events ACTION path — wiring tests.
 *
 * The daemon replays its whole event buffer on every (re)connect, stamping
 * each re-delivered frame `"replayed": true` server-side. `shouldActOnFrame`
 * (via worldEvents' `frameReplayed`) treats that marker as authoritative and
 * keeps the per-connection epoch over the daemon's own timestamps as the
 * fallback for unmarked frames (older daemons; frames emitted while
 * disconnected), and `routeGlobalFrame` enforces "replayed frames are
 * RECORDED in the trace but never ACTED on". Without this gate a sleep/wake
 * reconnect re-delivered an hours-old app_navigate and yanked the user.
 *
 * `../lib/api` is mocked (the openItem-test pattern) so importing the store +
 * hook module touches no network. `reason` is omitted from every payload so
 * the DOM-only navigation cue never runs under the node test env.
 */

import { describe, expect, it, beforeEach, vi } from 'vitest';

vi.mock('../lib/api', () => ({
  api: {},
  apiFetch: vi.fn(),
  extractText: vi.fn(() => ''),
  extractThinking: vi.fn(() => ''),
  fileToBase64: vi.fn(),
  readerIngest: vi.fn(),
  getApiBaseUrl: vi.fn(() => 'http://localhost:1234'),
}));

// Imported AFTER the mock is registered (vi.mock is hoisted above imports).
import { dispatchNavigate, hydrateHarnessOnGlobalConnection, shouldActOnFrame, routeGlobalFrame } from './useAppNavigate';
import { useCommandCenter } from '../lib/store';
import { _resetTraceDedupe } from '../lib/traceEvents';
import { useAppNavigationRequests } from '../lib/appNavigationRequests';

/** Connection opened at noon; the daemon's replay burst predates it. */
const EPOCH = Date.parse('2026-07-18T12:00:00Z');
const STALE_TS = '2026-07-18T09:00:00Z'; // hours-old buffered frame
const LIVE_TS = '2026-07-18T12:00:05Z'; // emitted after this connection opened

const ACTION_TYPES = ['app_navigate', 'app_action', 'app_open_item', 'project_launch', 'app_clipboard', 'browser_navigate_requested'];

let seq = 0;
function frame(type: string, payload: Record<string, unknown>, timestamp?: string): unknown {
  return { id: `evt-${seq++}`, type, timestamp, payload };
}

function handlers() {
  return { navigate: vi.fn(), launch: vi.fn(), browserNavigate: vi.fn(), theme: 'dark' as const };
}

beforeEach(() => {
  _resetTraceDedupe();
  useCommandCenter.setState({ events: [], goalDetail: null, chatDockOpen: false, workspaces: [], activePanel: 'chat', activeWorkspaceId: null, pendingProjectNavigation: null, pendingPersonNavigation: null });
  useAppNavigationRequests.setState({ projectLens: null, projectNotes: null, worldPlace: null, recordOpen: null, homeFocus: null, automateArea: null, financeArea: null });
});

describe('shouldActOnFrame — per-connection replay gate', () => {
  it('rejects every action type when the frame predates the connection', () => {
    for (const type of ACTION_TYPES) {
      expect(shouldActOnFrame(frame(type, {}, STALE_TS), EPOCH)).toBe(false);
    }
  });

  it('passes every action type when the frame is live for this connection', () => {
    for (const type of ACTION_TYPES) {
      expect(shouldActOnFrame(frame(type, {}, LIVE_TS), EPOCH)).toBe(true);
    }
  });

  it('never acts on non-action frames, even live ones (trace-only)', () => {
    expect(shouldActOnFrame(frame('agent_state_changed', { state: 'working' }, LIVE_TS), EPOCH)).toBe(false);
    expect(shouldActOnFrame(frame('memory_recalled', { query: 'q' }, LIVE_TS), EPOCH)).toBe(false);
  });

  it('treats an untimestamped action frame as live (daemon stamps everything; absence = test frame)', () => {
    expect(shouldActOnFrame(frame('app_navigate', { tool_type: 'build' }), EPOCH)).toBe(true);
  });

  it('treats a timestamp exactly at the epoch as live (only strictly-earlier frames are replay)', () => {
    expect(shouldActOnFrame(frame('app_navigate', {}, new Date(EPOCH).toISOString()), EPOCH)).toBe(true);
  });

  it('rejects malformed frames outright', () => {
    expect(shouldActOnFrame(null, EPOCH)).toBe(false);
    expect(shouldActOnFrame('app_navigate', EPOCH)).toBe(false);
    expect(shouldActOnFrame({ payload: {} }, EPOCH)).toBe(false);
  });
});

describe('shouldActOnFrame — server-side replay marker (authoritative)', () => {
  /** A frame the daemon stamped as buffer re-delivery. */
  function marked(type: string, timestamp?: string): unknown {
    return { ...(frame(type, {}, timestamp) as object), replayed: true };
  }

  it('never acts on a server-marked frame, even one stamped after this connection opened', () => {
    // A reconnect replay of a frame emitted while we were disconnected: its
    // timestamp postdates the OLD epoch and could postdate a skewed clock's
    // new epoch too — the marker closes the #770 clock-skew caveat.
    for (const type of ACTION_TYPES) {
      expect(shouldActOnFrame(marked(type, LIVE_TS), EPOCH)).toBe(false);
    }
  });

  it('never acts on a server-marked frame without a timestamp (marker needs no clock at all)', () => {
    expect(shouldActOnFrame(marked('app_navigate'), EPOCH)).toBe(false);
  });

  it('keeps the epoch fallback for unmarked frames (older daemons)', () => {
    // These frames carry no marker — exactly what an older daemon sends — and
    // must classify exactly as before the marker existed.
    expect(shouldActOnFrame(frame('app_navigate', {}, STALE_TS), EPOCH)).toBe(false);
    expect(shouldActOnFrame(frame('app_navigate', {}, LIVE_TS), EPOCH)).toBe(true);
  });

  it('an explicit replayed:false does not overrule the epoch guard (marker is one-directional)', () => {
    const f = { ...(frame('app_navigate', {}, STALE_TS) as object), replayed: false };
    expect(shouldActOnFrame(f, EPOCH)).toBe(false);
  });
});

describe('routeGlobalFrame — replayed frames are recorded, never acted on', () => {
  it('records replayed browser navigation but never queues a tab', () => {
    const h = handlers();
    const f = { ...(frame('browser_navigate_requested', {
      url: 'https://example.test/', request_id: 'expired', deadline_unix_ms: Date.now() + 5_000,
    }, LIVE_TS) as object), replayed: true };
    routeGlobalFrame(f, EPOCH, h);
    expect(useCommandCenter.getState().events.map(e => e.event_type)).toEqual(['browser_navigate_requested']);
    expect(h.browserNavigate).not.toHaveBeenCalled();
  });

  it('leaves a phone-approved browser measurement for the Mac when this listener is web-only', () => {
    const h = handlers();
    routeGlobalFrame(frame('browser_navigate_requested', {
      url: 'https://example.test/', request_id: 'phone', deadline_unix_ms: Date.now() + 5_000, remote_audit: true,
    }, LIVE_TS), EPOCH, h);
    expect(useCommandCenter.getState().events.map(e => e.event_type)).toEqual(['browser_navigate_requested']);
    expect(h.browserNavigate).not.toHaveBeenCalled();
  });

  it('dispatches a live browser navigation to the app-level browser host', () => {
    const h = handlers();
    const payload = { url: 'https://example.test/', request_id: 'live-1', deadline_unix_ms: Date.now() + 5_000 };
    routeGlobalFrame(frame('browser_navigate_requested', payload, LIVE_TS), EPOCH, h);
    expect(h.browserNavigate).toHaveBeenCalledWith(payload);
  });

  it('records a replayed app_navigate in the trace WITHOUT navigating', () => {
    const h = handlers();
    routeGlobalFrame(frame('app_navigate', { tool_type: 'build' }, STALE_TS), EPOCH, h);
    expect(useCommandCenter.getState().events.map(e => e.event_type)).toEqual(['app_navigate']);
    expect(h.navigate).not.toHaveBeenCalled();
  });

  it('records a server-marked app_navigate in the trace WITHOUT navigating, even with a live timestamp', () => {
    const h = handlers();
    const f = { ...(frame('app_navigate', { tool_type: 'build' }, LIVE_TS) as object), replayed: true };
    routeGlobalFrame(f, EPOCH, h);
    expect(useCommandCenter.getState().events.map(e => e.event_type)).toEqual(['app_navigate']);
    expect(h.navigate).not.toHaveBeenCalled();
  });

  it('acknowledges the exact live navigation envelope only after its handler accepts the route', () => {
    const ack = vi.fn();
    const accepted = { ...frame('app_navigate', { tool_type: 'finance', section: 'research' }, LIVE_TS) as object, id: 'nav-live-accept' };
    routeGlobalFrame(accepted, EPOCH, {
      navigate: vi.fn(() => true), acknowledgeNavigation: ack, launch: vi.fn(), theme: 'dark',
    });
    expect(ack).toHaveBeenCalledTimes(1);
    expect(ack).toHaveBeenCalledWith('nav-live-accept', true);

    const rejected = { ...frame('app_navigate', { tool_type: 'finance', section: 'unsupported' }, LIVE_TS) as object, id: 'nav-live-reject' };
    routeGlobalFrame(rejected, EPOCH, {
      navigate: vi.fn(() => false), acknowledgeNavigation: ack, launch: vi.fn(), theme: 'dark',
    });
    expect(ack).toHaveBeenLastCalledWith('nav-live-reject', false);

    const replay = { ...frame('app_navigate', { tool_type: 'finance' }, LIVE_TS) as object, replayed: true, id: 'nav-replay' };
    routeGlobalFrame(replay, EPOCH, {
      navigate: vi.fn(() => true), acknowledgeNavigation: ack, launch: vi.fn(), theme: 'dark',
    });
    expect(ack).not.toHaveBeenCalledWith('nav-replay', true);
  });

  it('only acknowledges navigation to existing automation views and the meeting library', () => {
    useCommandCenter.setState({
      workspaces: [{ id: 'jobs', layoutJson: { type: 'panel', tool: 'automate' } }] as never,
      switchWorkspace: id => useCommandCenter.setState({ activeWorkspaceId: id }),
    });
    for (const area of ['automations', 'create', 'activity', 'skills']) {
      expect(dispatchNavigate({ tool_type: 'automate', section: area })).toBe(true);
      expect(useAppNavigationRequests.getState().automateArea).toEqual({ area });
    }
    expect(dispatchNavigate({ tool_type: 'automate', section: 'run' })).toBe(false);
    expect(useAppNavigationRequests.getState().automateArea).toEqual({ area: 'skills' });
    useCommandCenter.getState().openMeeting('prior');
    expect(dispatchNavigate({ panel_type: 'overlay', tool_type: 'meetings', section: 'record' })).toBe(false);
    expect(dispatchNavigate({ panel_type: 'overlay', tool_type: 'meetings' })).toBe(true);
    expect(useCommandCenter.getState().activePanel).toBe('meetings');
    expect(useCommandCenter.getState().activeMeeting).toBeNull();
    expect(useAppNavigationRequests.getState().recordOpen).toBeNull();
  });

  it('acknowledges only after the exact Finance target is accepted into hosted UI state', () => {
    useCommandCenter.setState({
      workspaces: [{ id: 'finance-workspace', layoutJson: { type: 'panel', tool: 'finance' } }] as never,
      switchWorkspace: (id: string) => useCommandCenter.setState({ activeWorkspaceId: id }),
    });
    const ack = vi.fn();
    const accepted = { ...frame('app_navigate', { tool_type: 'finance', section: 'research' }, LIVE_TS) as object, id: 'nav-finance-research' };
    routeGlobalFrame(accepted, EPOCH, {
      navigate: dispatchNavigate, acknowledgeNavigation: ack, launch: vi.fn(), theme: 'dark',
    });
    expect(ack).toHaveBeenCalledWith('nav-finance-research', true);
    expect(useCommandCenter.getState().activeWorkspaceId).toBe('finance-workspace');
    expect(useAppNavigationRequests.getState().financeArea).toEqual({ area: 'research' });

    const rejected = { ...frame('app_navigate', { tool_type: 'finance', section: 'unsupported' }, LIVE_TS) as object, id: 'nav-finance-invalid' };
    routeGlobalFrame(rejected, EPOCH, {
      navigate: dispatchNavigate, acknowledgeNavigation: ack, launch: vi.fn(), theme: 'dark',
    });
    expect(ack).toHaveBeenLastCalledWith('nav-finance-invalid', false);
    expect(useAppNavigationRequests.getState().financeArea).toEqual({ area: 'research' });
  });

  it('records AND navigates on a live app_navigate', () => {
    const h = handlers();
    routeGlobalFrame(frame('app_navigate', { tool_type: 'build' }, LIVE_TS), EPOCH, h);
    expect(useCommandCenter.getState().events).toHaveLength(1);
    expect(h.navigate).toHaveBeenCalledWith({ tool_type: 'build' });
  });

  it('does not launch a terminal for a replayed project_launch', () => {
    const h = handlers();
    routeGlobalFrame(frame('project_launch', { root_path: '/tmp/p' }, STALE_TS), EPOCH, h);
    expect(h.launch).not.toHaveBeenCalled();
    routeGlobalFrame(frame('project_launch', { root_path: '/tmp/p' }, LIVE_TS), EPOCH, h);
    expect(h.launch).toHaveBeenCalledWith({ root_path: '/tmp/p' });
  });

  it('does not open an item for a replayed app_open_item, but does for a live one', () => {
    const h = handlers();
    const payload = { kind: 'goal', project_id: 'p1', card_id: 'c1' };
    routeGlobalFrame(frame('app_open_item', payload, STALE_TS), EPOCH, h);
    expect(useCommandCenter.getState().goalDetail).toBeNull();
    routeGlobalFrame(frame('app_open_item', payload, LIVE_TS), EPOCH, h);
    expect(useCommandCenter.getState().goalDetail).toEqual({ projectId: 'p1', cardId: 'c1' });
  });

  it('does not act on a surface for a replayed app_action, but does for a live one', () => {
    const h = handlers();
    const payload = { surface: 'chat', action: 'open' };
    routeGlobalFrame(frame('app_action', payload, STALE_TS), EPOCH, h);
    expect(useCommandCenter.getState().chatDockOpen).toBe(false);
    routeGlobalFrame(frame('app_action', payload, LIVE_TS), EPOCH, h);
    expect(useCommandCenter.getState().chatDockOpen).toBe(true);
  });

  it('reconnect replay of an already-seen live frame: neither re-recorded nor re-acted', () => {
    const h = handlers();
    // Connection 1: the frame arrives live — acted on and recorded.
    const evt = frame('app_navigate', { tool_type: 'build' }, LIVE_TS);
    routeGlobalFrame(evt, EPOCH, h);
    expect(h.navigate).toHaveBeenCalledTimes(1);
    expect(useCommandCenter.getState().events).toHaveLength(1);
    // Connection 2 (post-sleep reconnect): the daemon replays its buffer and
    // re-delivers the SAME envelope. The new connection's epoch postdates the
    // frame, so it must not re-navigate — and the id dedupe drops the record.
    const reconnectEpoch = Date.parse('2026-07-18T15:00:00Z');
    routeGlobalFrame(evt, reconnectEpoch, h);
    expect(h.navigate).toHaveBeenCalledTimes(1);
    expect(useCommandCenter.getState().events).toHaveLength(1);
  });

  it('still records non-action frames (trace-only path unchanged)', () => {
    const h = handlers();
    routeGlobalFrame(frame('agent_state_changed', { agent_id: 'a', state: 'working' }, LIVE_TS), EPOCH, h);
    expect(useCommandCenter.getState().events.map(e => e.event_type)).toEqual(['agent_state_changed']);
    expect(h.navigate).not.toHaveBeenCalled();
    expect(h.launch).not.toHaveBeenCalled();
  });
});

describe('global reconnect → Build hydration', () => {
  it('invokes the store hydration action once per global connection boundary', () => {
    const original = useCommandCenter.getState().hydrateCodingHarness;
    const hydrate = vi.fn();
    useCommandCenter.setState({ hydrateCodingHarness: hydrate });
    hydrateHarnessOnGlobalConnection();
    expect(hydrate).toHaveBeenCalledTimes(1);
    useCommandCenter.setState({ hydrateCodingHarness: original });
  });
});
