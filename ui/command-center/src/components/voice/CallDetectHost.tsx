/**
 * CallDetectHost — mounts once with the rail (which never unmounts in the main window) and
 * feeds the call-offer store: the shell's events, the snapshot after a reload, the calendar,
 * the never list, and whether Permagent is the app in front. It draws nothing.
 *
 * It reads and listens; it never starts, stops or pauses a recording.
 */
import { useEffect } from 'react';
import { tabOfferKey } from '../../lib/callDecider';
import { useCallOfferStore } from '../../lib/callOfferStore';
import { calendarNow, callSnapshot, listenCallEvents, neverList, watchAppFrontmost } from '../../lib/callDetect';

/** The calendar is asked at most once a minute, and when a new call begins (so its title is in
 *  place before the offer, not after it). */
export const CALENDAR_POLL_MS = 60_000;
const CALENDAR_MIN_GAP_MS = 10_000;

export function CallDetectHost() {
  useEffect(() => {
    const store = useCallOfferStore.getState;
    let alive = true;
    let lastCalendar = 0;
    const refreshCalendar = async (force = false) => {
      const now = Date.now();
      if (!store().state.config.enabled || (!force && now - lastCalendar < CALENDAR_MIN_GAP_MS)) return;
      lastCalendar = now;
      const e = await calendarNow();
      if (alive) store().setCalendar(e);
    };

    const stopFront = watchAppFrontmost(front => store().patchEnv({ appFrontmost: front }));
    void neverList().then(list => { if (alive && list) store().setNever(list); });
    void refreshCalendar(true);
    const poll = setInterval(() => { void refreshCalendar(true); }, CALENDAR_POLL_MS);

    // Events first, snapshot after: whatever a late mount missed is in the snapshot, and a repeated
    // session is the same session (its `sinceMs` is its id).
    let unlisten: (() => void) | null = null;
    void listenCallEvents({
      signal: s => {
        const known = store().state.tabs[s.webviewId];
        store().dispatch({ type: 'signal', webviewId: s.webviewId, mic: s.mic, cam: s.cam, sinceMs: s.sinceMs });
        if (!known || known.session !== s.sinceMs) void refreshCalendar();
      },
      cleared: c => {
        store().dispatch({ type: 'cleared', webviewId: c.webviewId, reason: c.reason });
        if (c.reason === 'closed') store().noteShellClosed(c.webviewId);
      },
    }).then(off => { if (alive) unlisten = off; else off(); }, () => { /* no events: the glyph and offers stay quiet */ });
    void callSnapshot().then(snap => {
      if (!alive || !snap) return;
      for (const t of snap.tabs) {
        if (t.dismissed) store().dispatch({ type: 'markDismissed', keys: [tabOfferKey(t.webviewId, t.sinceMs)] });
        store().dispatch({ type: 'signal', webviewId: t.webviewId, mic: t.mic, cam: t.cam, sinceMs: t.sinceMs });
      }
    });
    return () => { alive = false; clearInterval(poll); stopFront(); unlisten?.(); };
  }, []);
  return null;
}
