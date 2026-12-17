/**
 * Where Henry is while voice stays live: seated in World, floating off toward
 * a tab, away (a persistent orb stands in), or coming back. Pure so the
 * transitions are tested without a renderer. The voice socket is untouched by
 * any of this; VoiceHost owns it.
 */
export type PresencePhase = 'world_seated' | 'departing' | 'away' | 'returning';
export type PresenceDirection = 'left' | 'right';

export interface PresenceState {
  phase: PresencePhase;
  direction: PresenceDirection;
  /** When the current phase began (ms epoch); the avatar curve reads this. */
  since: number;
  /** True when the departure is a 150 ms fade instead of a float (Reduce Motion or a manual switch). */
  fadeOnly: boolean;
}

export type PresenceEvent =
  | { type: 'depart'; direction: PresenceDirection; fadeOnly: boolean; now: number }
  | { type: 'departed' }
  | { type: 'return'; now: number }
  | { type: 'returned' }
  | { type: 'reset' };

export const INITIAL_PRESENCE: PresenceState = {
  phase: 'world_seated', direction: 'right', since: 0, fadeOnly: false,
};

export function presenceReducer(s: PresenceState, e: PresenceEvent): PresenceState {
  switch (e.type) {
    case 'depart':
      // A float in flight is never restarted or reversed; it finishes.
      if (s.phase === 'departing' || s.phase === 'away') return s;
      return { phase: 'departing', direction: e.direction, since: e.now, fadeOnly: e.fadeOnly };
    case 'departed':
      return s.phase === 'departing' ? { ...s, phase: 'away' } : s;
    case 'return':
      if (s.phase === 'away') return { ...s, phase: 'returning', since: e.now };
      // Back in World before the float finished: settle straight to seated.
      if (s.phase === 'departing') return INITIAL_PRESENCE;
      return s;
    case 'returned':
      return s.phase === 'returning' ? { ...s, phase: 'world_seated' } : s;
    case 'reset':
      return INITIAL_PRESENCE;
  }
}

/** Tab order used only to pick the side Henry leaves toward. */
const TAB_ORDER = [
  'chat', 'skills', 'world', 'terminal', 'browser', 'memory', 'dashboard',
  'build', 'automate', 'projects', 'people', 'grow', 'finance',
];

export function departureDirection(target: string | undefined): PresenceDirection {
  const t = TAB_ORDER.indexOf(target ?? '');
  const here = TAB_ORDER.indexOf('world');
  return t === -1 || t > here ? 'right' : 'left';
}

/** The persistent orb shows while voice is live and Henry is not on screen. */
export function showPresenceOrb(opts: {
  voiceLive: boolean; phase: PresencePhase; worldConversation: boolean; chatOrbVisible: boolean;
  /** The floating Henry window is up: it stands in, so the in-app orb hides. */
  floatShown?: boolean;
  /** World is the open panel (it has its own Henry). */
  worldPanel?: boolean;
}): boolean {
  if (opts.floatShown || !opts.voiceLive || opts.worldConversation || opts.chatOrbVisible) return false;
  if (opts.phase === 'away' || opts.phase === 'departing') return true;
  // Voice is live and nothing else shows a control for it: the widget is
  // closed or hidden and the dock orb is not on screen. Never leave a live
  // microphone without a visible way to end it.
  return opts.worldPanel === false && opts.phase !== 'returning';
}
