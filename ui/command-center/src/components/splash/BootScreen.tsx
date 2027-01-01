import { useEffect, useRef, useState } from 'react';
import { GlassView } from '../common/GlassView';
import { duration, ease, font, space, textSize } from '../../styles/tokens';
import { Mobius, type MobiusState } from '../mobius/Mobius';
import { useTheme } from '../../styles/useTheme';
import { TITLEBAR_HEIGHT } from '../../lib/windowChrome';
import { Button } from '../common/Button';
import { api } from '../../lib/api';
import { getDaemonTokenError } from '../../lib/daemonAuth';
import { classifyStartupConfig } from '../../lib/startupConfig';
import { useDaemonFailure } from './useDaemonFailure';

interface Props {
  /** Called once the background service answers with a valid config: `app`
   *  when setup is complete, `wizard` for a first run. */
  onReady: (route: 'app' | 'wizard') => void;
  /** Called when it answers with a config that is not valid. That is not a
   *  first run, so it must not open setup over it. */
  onMalformed: () => void;
}

export const BOOT_DEADLINE_MS = 10_000;
export const BOOT_ATTEMPT_MS = 2_000;
const MAX_ATTEMPTS = 10;
const RETRY_DELAY_MS = 1000;

const steps = {
  opening: 'Starting Permagent…',
  copying_database: 'Making a safety copy of your data…',
  updating_database: 'Updating your data…',
};
type Step = keyof typeof steps;
type Status = 'starting' | 'connecting' | 'retrying' | 'failed' | 'unpaired';

declare global {
  interface Window {
    /** Injected at document start by the native launch-clock plugin. */
    __PERMAGENT_LAUNCH_EPOCH_MS__?: number;
  }
}

/** The injected launch epoch only describes the FIRST page load of the process.
 *  A reload or a later window (chat pop-out, pane window) begins long after
 *  launch and must get its own full budget from its own page origin. */
export const FIRST_LOAD_BOUND_MS = 5_000;

function bootBaseMs(): number {
  const origin = performance.timeOrigin;
  const epoch = window.__PERMAGENT_LAUNCH_EPOCH_MS__;
  if (typeof epoch === 'number' && Number.isFinite(epoch) && epoch > 0
    && origin - epoch <= FIRST_LOAD_BOUND_MS) {
    return epoch;
  }
  return origin;
}

function remainingSeconds(deadline: number): number {
  return Math.max(0, Math.ceil((deadline - Date.now()) / 100) / 10);
}

/**
 * The daemon-connecting boot state — shown between the logo splash and the
 * running app while the frontend waits for the local daemon to answer.
 *
 * Previously this was a blank filled `<div>` for up to ~10s, and a silent
 * failure fell through to the wizard with no explanation. Neither state told
 * the person anything true about what was happening, which is the thing this
 * component exists to fix: honest copy for "connecting", "still waiting", and
 * — the state that did not exist before — "it did not come up", with a real
 * retry affordance instead of a guess. No fake progress bar: there is nothing
 * to show a fraction of, only an attempt count, which is what is shown.
 */
export function BootScreen({ onReady, onMalformed }: Props) {
  const { colors, reduceMotion } = useTheme();
  // Shell startup and page loading spend the same budget as connection attempts.
  // Retry starts a new connection loop. Progress extends the current one.
  const [deadline, setDeadline] = useState(() => bootBaseMs() + BOOT_DEADLINE_MS);
  const [status, setStatus] = useState<Status>(() => Date.now() >= deadline ? 'failed' : 'connecting');
  const failureDetail = useDaemonFailure();
  const [step, setStep] = useState<Step>('opening');
  const [slow, setSlow] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const [mounted, setMounted] = useState(false);

  useEffect(() => {
    const frame = requestAnimationFrame(() => setMounted(true));
    return () => cancelAnimationFrame(frame);
  }, []);

  const callbacks = useRef({ onReady, onMalformed });
  callbacks.current = { onReady, onMalformed };
  const [remaining, setRemaining] = useState(() => remainingSeconds(deadline));

  useEffect(() => {
    let finished = false;
    let current: AbortController | undefined;
    let deadlineTimer: ReturnType<typeof setTimeout> | undefined;
    let countdown: ReturnType<typeof setInterval> | undefined;
    let retryTimer: ReturnType<typeof setTimeout> | undefined;
    let attemptTimer: ReturnType<typeof setTimeout> | undefined;
    const stop = () => {
      finished = true;
      clearTimeout(deadlineTimer);
      clearInterval(countdown);
      clearTimeout(retryTimer);
      clearTimeout(attemptTimer);
      current?.abort();
    };
    const fail = () => { stop(); setRemaining(0); setStatus('failed'); };
    let until = deadline;
    let progress: Step | undefined;
    let since = 0;
    // A stalled request must not keep the screen waiting forever. Only a
    // recognized response from the starting service renews the time limit.
    const arm = () => {
      clearTimeout(deadlineTimer);
      deadlineTimer = setTimeout(fail, Math.max(0, until - Date.now()));
    };
    if (until <= Date.now()) { fail(); return stop; }
    arm();
    countdown = setInterval(() => {
      if (!progress) setRemaining(remainingSeconds(until));
    }, 250);
    setStatus('connecting');
    setAttempt(0);
    setRemaining(remainingSeconds(deadline));

    const connect = async (n: number) => {
      if (finished) return;
      const left = until - Date.now();
      if (left <= 0) { fail(); return; }
      setAttempt(n);
      if (!progress) setStatus(n === 1 ? 'connecting' : 'retrying');
      current = new AbortController();
      const controller = current;
      try {
        const config = await Promise.race([
          api.getStartupConfig(controller.signal),
          new Promise<never>((_, reject) => {
            controller.signal.addEventListener('abort', () => reject(new Error('Connection timed out')), { once: true });
            attemptTimer = setTimeout(() => controller.abort(), Math.min(BOOT_ATTEMPT_MS, left));
          }),
        ]);
        if (finished) return;
        if (Date.now() >= until) { fail(); return; }
        const route = classifyStartupConfig(config);
        stop();
        if (route === 'malformed') callbacks.current.onMalformed();
        else callbacks.current.onReady(route);
      } catch (e) {
        clearTimeout(attemptTimer);
        if (finished) return;
        if ((e as { status?: number } | null)?.status === 401 && getDaemonTokenError()) {
          stop(); setStatus('unpaired'); return;
        }
        const error = e as { status?: number; body?: { status?: unknown; step?: unknown } } | null;
        const next = error?.body?.step;
        if (error?.status === 503 && error.body?.status === 'starting'
          && (next === 'opening' || next === 'copying_database' || next === 'updating_database')) {
          const now = Date.now();
          if (progress !== next) since = now;
          progress = next;
          until = now + BOOT_DEADLINE_MS;
          arm();
          setStep(next);
          setSlow(now - since >= 300_000);
          setStatus('starting');
          retryTimer = setTimeout(() => void connect(1), 500);
          return;
        }
        if (Date.now() >= until) { fail(); return; }
        if (n >= MAX_ATTEMPTS) return; // The deadline timer owns the final half-second.
        progress = undefined;
        setStatus('retrying');
        retryTimer = setTimeout(() => void connect(n + 1), Math.min(RETRY_DELAY_MS, until - Date.now()));
      }
    };
    void connect(1);
    return stop;
  }, [deadline]);

  const copy = status === 'starting'
    ? {
        title: steps[step],
        sub: slow
          ? 'This is taking longer than usual. Please keep Permagent open. You can check the logs in ~/.permagent/logs/.'
          : step === 'opening' ? 'Please keep Permagent open.' : 'This can take a minute. Please keep Permagent open.',
      }
    : status === 'unpaired'
    ? {
        title: /pairing link/i.test(getDaemonTokenError() ?? '')
          ? 'This pairing link is invalid or has expired'
          : "This browser isn't paired",
        sub: /pairing link/i.test(getDaemonTokenError() ?? '')
          ? 'Pairing links work once. Create a new one in Settings → Devices and open it in this browser.'
          : 'Open Permagent on your hub and pair this device from Settings → Devices.',
      }
    : status === 'failed'
    ? {
        title: "Couldn't reach Permagent's background service",
        sub: 'It may still be starting, or it failed to launch. Your setup and data are untouched. Try again in a moment.',
      }
    : status === 'retrying'
      ? { title: 'Still connecting…', sub: `Waiting for Permagent's background service (attempt ${attempt} of ${MAX_ATTEMPTS}).` }
      : { title: 'Connecting to Permagent…', sub: '' };

  // D9: spring token, under 500ms, gated on reduce motion — a plain instant
  // cut with the setting on, same as the splash it follows.
  const recovery = status === 'failed' || status === 'unpaired';
  // Recovery must be visible immediately, even if the shell spent the budget
  // before this component mounted or its entry fade finished.
  const fade = reduceMotion || recovery ? 'none' : `opacity ${duration.smooth}ms ${ease.smooth}`;
  // No reduce-motion routing needed here: Mobius freezes every state under
  // the setting at the source (see the `motionDisabled` gate in Mobius.tsx),
  // so 'calibrating'/'sleeping' are safe to use directly.
  const mobiusState: MobiusState = status === 'failed' || status === 'unpaired' ? 'sleeping' : 'calibrating';

  return (
    <GlassView
      style={{
        position: 'fixed', inset: 0, paddingTop: TITLEBAR_HEIGHT,
        display: 'flex', flexDirection: 'column',
        alignItems: 'center', justifyContent: 'center',
        opacity: mounted || recovery ? 1 : 0,
        transition: fade,
      }}
    >
      <Mobius size={120} state={mobiusState} glow={status === 'failed' || status === 'unpaired' ? 0 : 1} />
      <div style={{ marginTop: space.huge, textAlign: 'center', maxWidth: 320 }}>
        <p role="status" aria-live="polite" style={{
          fontFamily: font.display, fontSize: textSize.body, fontWeight: 600,
          color: colors.text,
        }}>
          {copy.title}
        </p>
        {copy.sub && (
          <p style={{
            fontFamily: font.body, fontSize: textSize.small, fontWeight: 400,
            color: colors.textMuted, marginTop: space.md,
          }}>
            {copy.sub}
          </p>
        )}
        {(status === 'connecting' || status === 'retrying') && <p style={{ color: colors.textMuted, marginTop: space.md }}>Connection check: {remaining}s remaining</p>}
        {failureDetail && (status === 'connecting' || status === 'retrying' || status === 'failed') && (
          <p style={{
            fontFamily: font.body, fontSize: textSize.small, fontWeight: 400,
            color: colors.textMuted, marginTop: space.md,
          }}>
            Background service: {failureDetail}
          </p>
        )}
        {(status === 'failed' || status === 'unpaired') && (
          <div style={{ marginTop: space.xxl, display: 'flex', justifyContent: 'center' }}>
            <Button colors={colors} variant="primary" size="regular" onClick={() => setDeadline(Date.now() + BOOT_DEADLINE_MS)}>
              Retry
            </Button>
          </div>
        )}
      </div>
    </GlassView>
  );
}
