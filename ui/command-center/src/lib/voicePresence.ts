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

/**
 * The persistent orb shows while voice is live and no other surface shows a
 * voice control: not the floating widget, not the seated World table, not a
 * popped-out chat window, and not any registered surface (the dock, a chat
 * panel; see lib/voiceSurfaces). A live microphone therefore always has
 * exactly one visible way to end it.
 */
export function showPresenceOrb(opts: {
  voiceLive: boolean; phase: PresencePhase; worldConversation: boolean; chatOrbVisible: boolean;
  /** The floating Henry window is up: it stands in, so the in-app orb hides. */
  floatShown?: boolean;
  /** Chat is popped out into its own window, which has its own voice control. */
  chatWindowOpen?: boolean;
  /** Some registered surface (dock, chat panel) shows a voice control. */
  surfaceShown?: boolean;
}): boolean {
  if (opts.floatShown || !opts.voiceLive || opts.worldConversation || opts.chatOrbVisible) return false;
  if (opts.chatWindowOpen || opts.surfaceShown) return false;
  return opts.phase !== 'returning';
}
