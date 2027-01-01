// One question to /api/henry/status for everybody in the World who shows the answer.
//
// It is asked while somebody subscribes and the page is visible: every two seconds,
// one at a time, and given up after ten. Subscribe only while on screen: a hidden
// workspace stays mounted (lib/workspaceVisibility).

import { api, loadDaemonToken } from '../../../lib/api';
import { onRepaintRegain } from '../../../lib/repaintOnRegain';

export type HenryStatusAnswer = Awaited<ReturnType<typeof api.getHenryStatus>>;

/** `null`: the daemon cannot be seen (no credential, no answer in time, a refusal). */
type Viewer = (answer: HenryStatusAnswer | null) => void;

const POLL_MS = 2_000;
const GIVE_UP_MS = 10_000;

const viewers = new Set<Viewer>();
let ticker: ReturnType<typeof setInterval> | undefined;
let running: AbortController | null = null;
let pushes = 0;
let offRegain: (() => void) | undefined;

/** The daemon pushed Henry's state. An answer to an older question must not replace it. */
export function noteHenryPush(): void {
  pushes += 1;
}

async function question(signal: AbortSignal): Promise<HenryStatusAnswer | null> {
  // No credential, no request: the daemon would refuse each one (an unpaired tab
  // once sent 804 in 11 minutes). `loadDaemonToken` is local and is read again on
  // every tick, so pairing this browser starts the real poll by itself.
  if (!(await loadDaemonToken()) || signal.aborted) return null;
  return api.getHenryStatus(signal);
}

async function ask(): Promise<void> {
  if (running) return;
  const request = new AbortController();
  running = request;
  const pushesBefore = pushes;
  const giveUp = setTimeout(() => request.abort(), GIVE_UP_MS);
  // Raced, because the read of the token cannot be aborted.
  const aborted = new Promise<never>((_, reject) => {
    request.signal.addEventListener('abort', () => reject(new Error('given up')), { once: true });
  });
  const answer = await Promise.race([question(request.signal), aborted]).catch(() => null);
  clearTimeout(giveUp);
  if (running !== request) return; // stopped meanwhile
  running = null;
  if (pushes !== pushesBefore) return;
  for (const viewer of [...viewers]) viewer(answer);
}

/** After a minimise macOS can leave the page "hidden" for good, also with the focus in it. */
const pageIsSeen = () => document.visibilityState !== 'hidden' || document.hasFocus();

function start(): void {
  if (ticker !== undefined || !pageIsSeen()) return;
  ticker = setInterval(() => void ask(), POLL_MS);
  void ask();
}

function stop(): void {
  clearInterval(ticker);
  ticker = undefined;
  running?.abort();
  running = null;
}

function stopWhenHidden(): void {
  if (document.visibilityState === 'hidden') stop();
}

/** Asks at once, also for a second viewer, then every two seconds until all have left. */
export function subscribeHenryStatus(viewer: Viewer): () => void {
  viewers.add(viewer);
  if (viewers.size === 1) {
    document.addEventListener('visibilitychange', stopWhenHidden);
    // Also on focus, see `pageIsSeen`.
    offRegain = onRepaintRegain(start);
    start();
  } else if (ticker !== undefined) {
    void ask();
  }
  return () => {
    viewers.delete(viewer);
    if (viewers.size > 0) return;
    document.removeEventListener('visibilitychange', stopWhenHidden);
    offRegain?.();
    stop();
  };
}
