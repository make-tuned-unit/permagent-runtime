/**
 * callOfferStore — the one running Decider of this window, shared by every surface
 * (the Browser's offer row and tab glyph, the rail block and dot, the live panel's hints,
 * Settings). It owns the clock: after every change it sleeps until the Decider's next
 * wake and ticks. Nothing here talks to the shell; `CallDetectHost` feeds it the facts
 * and `lib/callDetect.ts` is the only adapter.
 *
 * Detection never starts anything: `takeNotes` only leaves a request for the recorder's
 * container, which opens Start pre-filled. The owner presses Start.
 */
import { create } from 'zustand';
import {
  decide, initialState, nextWakeAt, prefillForOffer, reduce,
  type Action, type CalEvent, type Decision, type DeciderState, type Env, type NeverEntry, type Offer, type StartPrefill, type TabMeta,
} from './callDecider';
import { declineNever, declineOnce, loadOfferEnabled, loadOfferSeen, neverRemove, saveOfferEnabled, saveOfferSeen } from './callDetect';

/** The two close signals (the shell's `closed` event and the Browser's own confirmed close) must agree within this. */
export const OWNER_CLOSE_WINDOW_MS = 5000;

type Distribute<T> = T extends unknown ? Omit<T, 'now'> : never;
export type StoreAction = Distribute<Action>;

export interface TakeNotesRequest { seq: number; prefill: StartPrefill; fromTab: boolean; anchor: HTMLElement | null }

interface CallOfferStore {
  state: DeciderState;
  decision: Decision;
  request: TakeNotesRequest | null;
  /** Apply a fact or a choice. Time is the store's own. */
  dispatch: (a: StoreAction) => void;
  /** One Browser's tabs and which is active. `id` is the Browser instance: two Build workspaces never clobber each other. */
  publishBrowser: (id: string, tabs: TabMeta[], activeWebviewId: string | null) => void;
  /** Whether that Browser can be seen (a hidden workspace gives it a zero-size rectangle). */
  setBrowserVisible: (id: string, visible: boolean) => void;
  clearBrowser: (id: string) => void;
  patchEnv: (env: Partial<Env>) => void;
  setCalendar: (e: CalEvent | null) => void;
  /** "Not this one": remembered here and, for a tab, in the shell. */
  dismiss: (offer: Offer) => void;
  /** "Never for ...", from the note that follows a dismiss. */
  never: () => void;
  removeNever: (entry: NeverEntry) => void;
  setNever: (list: NeverEntry[]) => void;
  setEnabled: (on: boolean) => void;
  /** `Take notes`: ask the recorder's container to open Start with this offer in it. */
  takeNotes: (offer: Offer, anchor?: HTMLElement | null) => void;
  consumeRequest: (seq: number) => void;
  /** The shell said it closed a tab, and the Browser says the owner confirmed it: both, or it is not a close. */
  noteShellClosed: (webviewId: string) => void;
  noteOwnerClosed: (webviewId: string) => void;
  endIssued: () => void;
}

let timer: ReturnType<typeof setTimeout> | null = null;
let seq = 0;
/** Per Browser instance: its active tab and whether it is on screen. */
const browserViews = new Map<string, { active: string | null; visible: boolean }>();
const shellClosed = new Map<string, number>();
const ownerClosed = new Map<string, number>();

const knownTabs = new Map<string, TabMeta[]>();
/** Build is on screen when any Browser is visible; the tab in front is that Browser's active one. */
function browserEnv(): Pick<Env, 'buildVisible' | 'activeWebviewId'> {
  for (const v of browserViews.values()) if (v.visible) return { buildVisible: true, activeWebviewId: v.active };
  return { buildVisible: false, activeWebviewId: null };
}

function fresh(): DeciderState {
  return initialState({ enabled: loadOfferEnabled(), offerSeen: loadOfferSeen() });
}

export const useCallOfferStore = create<CallOfferStore>((set, get) => {
  const settle = (state: DeciderState, now: number, extra: Partial<CallOfferStore> = {}) => {
    const prev = get().decision;
    const decision = decide(state, now);
    // The first-offer wording ends once the first offer has gone.
    let st = state;
    if (prev.offer && !decision.offer && !state.config.offerSeen) {
      saveOfferSeen();
      st = reduce(state, { type: 'config', now, config: { offerSeen: true } });
    }
    set({ state: st, decision: st === state ? decision : decide(st, now), ...extra });
    if (timer) clearTimeout(timer);
    const at = nextWakeAt(st, now);
    timer = at === null ? null : setTimeout(() => { timer = null; get().dispatch({ type: 'tick' }); }, Math.max(20, at - Date.now()));
  };
  const apply = (a: StoreAction, extra: Partial<CallOfferStore> = {}) => {
    const now = Date.now();
    settle(reduce(get().state, { ...a, now } as Action), now, extra);
  };
  const initial = fresh();
  return {
    state: initial,
    decision: decide(initial, Date.now()),
    request: null,
    dispatch: a => apply(a),
    publishBrowser: (id, tabs, activeWebviewId) => {
      const cur = browserViews.get(id);
      browserViews.set(id, { active: activeWebviewId, visible: cur?.visible ?? true });
      // Every Browser's tabs, not just this one's: a second Build workspace has tabs of its own.
      knownTabs.set(id, tabs);
      apply({ type: 'tabMeta', tabs: [...knownTabs.values()].flat() });
      get().patchEnv(browserEnv());
    },
    setBrowserVisible: (id, visible) => {
      const cur = browserViews.get(id);
      if (!cur || cur.visible === visible) return;
      browserViews.set(id, { ...cur, visible });
      get().patchEnv(browserEnv());
    },
    clearBrowser: id => {
      browserViews.delete(id); knownTabs.delete(id);
      get().patchEnv(browserEnv());
    },
    patchEnv: env => {
      const cur = get().state.env;
      if ((Object.keys(env) as Array<keyof Env>).every(k => cur[k] === env[k])) return;
      apply({ type: 'env', env });
    },
    setCalendar: e => apply({ type: 'calendar', events: e ? [e] : [] }),
    dismiss: offer => {
      apply({ type: 'dismiss', offer });
      if (offer.kind === 'tab' && offer.webviewId) void declineOnce(offer.webviewId);
    },
    never: () => {
      const note = get().state.receipt;
      if (!note) return;
      const n = note.offer.never;
      apply({ type: 'never' });
      // The shell's list is the one that is kept; its answer replaces ours.
      void declineNever(n.kind === 'host' ? { host: n.id } : { bundleId: n.id }).then(list => { if (list) get().setNever(list); });
    },
    removeNever: entry => {
      get().setNever(get().state.config.never.filter(n => !(n.kind === entry.kind && n.id === entry.id)));
      void neverRemove(entry).then(list => { if (list) get().setNever(list); });
    },
    setNever: list => apply({ type: 'config', config: { never: list } }),
    setEnabled: on => { saveOfferEnabled(on); apply({ type: 'config', config: { enabled: on } }); },
    takeNotes: (offer, anchor = null) => {
      const request: TakeNotesRequest = { seq: ++seq, prefill: prefillForOffer(offer), fromTab: offer.kind === 'tab', anchor };
      set({ request });
    },
    consumeRequest: n => { if (get().request?.seq === n) set({ request: null }); },
    noteShellClosed: id => {
      const now = Date.now(); shellClosed.set(id, now);
      const o = ownerClosed.get(id);
      if (o !== undefined && now - o <= OWNER_CLOSE_WINDOW_MS) { ownerClosed.delete(id); shellClosed.delete(id); apply({ type: 'tabClosed', webviewId: id }); }
    },
    noteOwnerClosed: id => {
      const now = Date.now(); ownerClosed.set(id, now);
      const sh = shellClosed.get(id);
      if (sh !== undefined && now - sh <= OWNER_CLOSE_WINDOW_MS) { ownerClosed.delete(id); shellClosed.delete(id); apply({ type: 'tabClosed', webviewId: id }); }
    },
    endIssued: () => apply({ type: 'endIssued' }),
  };
});

/** For tests: a clean store, no timer. */
export function resetCallOfferStore(config?: Partial<DeciderState['config']>): void {
  if (timer) clearTimeout(timer);
  timer = null; seq = 0; shellClosed.clear(); ownerClosed.clear(); browserViews.clear(); knownTabs.clear();
  const state = config ? initialState({ enabled: true, offerSeen: false, ...config }) : fresh();
  useCallOfferStore.setState({ state, decision: decide(state, Date.now()), request: null });
}

/** The current decision, for surfaces. */
export const useCallDecision = (): Decision => useCallOfferStore(s => s.decision);
