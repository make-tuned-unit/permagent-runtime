import { memo, useEffect, useRef, useState } from 'react';
import { useTheme } from '../../styles/useTheme';
import { readWindowActive, subscribeWindowActivity } from '../../lib/windowActivity';

export type MobiusState = 'idle' | 'thinking' | 'speaking' | 'calibrating' | 'sleeping';

interface MobiusProps {
  size?: number;
  state?: MobiusState;
  logoMode?: boolean;
  glow?: number;
  className?: string;
  /**
   * Source frames advanced per tick. `2` plays the loop at double speed while
   * still swapping images at the state's normal rate — the splash needs to be
   * quicker without doubling decode pressure, which raising `fps` would do.
   * Keep this in lockstep with the iOS frame set (`MobiusFrames/`, every 2nd
   * source frame at 30fps) so both splashes run at the same visual speed.
   */
  frameStep?: number;
}

const FRAME_COUNT = 151;
const ASPECT = 1024 / 485; // source logo.webp dimensions (loading/active frames)
const IDLE_FRAME_COUNT = 63;
const IDLE_ASPECT = 1024 / 576; // idle pulse frames

const FPS: Record<MobiusState, number> = {
  idle: 13,       // 63 frames at 80ms each ≈ 12.5fps
  thinking: 30,
  speaking: 24,
  calibrating: 20,
  sleeping: 0,
};

/// Resolve a `public/` asset against the app's base path.
///
/// These were root-absolute (`/mobius/…`). That works in Tauri, where Vite is
/// built with `base: '/'`, and breaks everywhere else: the browser build uses
/// `base: '/ui/'` and the daemon serves the app from `nest_service("/ui", …)`,
/// so `/mobius/frame_000.webp` resolved to the origin root, which serves
/// nothing — the animation never loaded and the logo fell back to its alt text
/// for anyone opening the daemon-served UI in a browser.
function asset(path: string): string {
  return `${import.meta.env.BASE_URL}${path.replace(/^\//, '')}`;
}

function frameSrc(n: number): string {
  return asset(`mobius/frame_${String(n).padStart(3, '0')}.webp`);
}

function idleFrameSrc(n: number): string {
  return asset(`mobius-idle/frame_${String(n).padStart(2, '0')}.webp`);
}

// memo: props are all primitives, so a parent re-render with unchanged props
// never re-renders Mobius — its rAF frame state (and the animation) is preserved
// instead of being reset to frame 0. This is the guard against logo flicker.
export const Mobius = memo(function Mobius({
  size = 280,
  state = 'idle',
  logoMode: _logoMode = false,
  glow = 1,
  className,
  frameStep = 1,
}: MobiusProps) {
  const { mobiusGlow, idleAnim, reduceMotion } = useTheme();
  const [frame, setFrame] = useState(0);
  // The loop is decoration: it stops while the window is hidden or not key.
  const [windowActive, setWindowActive] = useState(readWindowActive);
  const rafRef = useRef<number>();
  const loopKeyRef = useRef('');
  const lastTime = useRef(0);

  // Apply appearance prefs
  const effectiveGlow = glow * (mobiusGlow / 100);
  const isIdle = state === 'idle';
  // Reduce Motion freezes every state, not just `idle` — `thinking`,
  // `speaking` and `calibrating` are rAF loops exactly like the idle pulse,
  // and the setting is a blanket "stop animating", not an idle-only one.
  // `idleAnim === 'still'` stays idle-only: it's a separate preference for
  // the resting pulse specifically, with no equivalent for the active loops.
  const motionDisabled = reduceMotion || (isIdle && idleAnim === 'still');
  const isAnimated = state !== 'sleeping' && !motionDisabled;
  const fps = motionDisabled ? 0 : (FPS[state] || 0);

  // Only the resting (idle) loop is ambient decoration that pauses with the window.
  const pausable = isIdle && isAnimated;
  useEffect(() => {
    if (!pausable) return;
    setWindowActive(readWindowActive());
    return subscribeWindowActivity(setWindowActive);
  }, [pausable]);

  // Preload frames once per set (a still logo never needs the frame sets)
  useEffect(() => {
    if (!isAnimated) return;
    if (isIdle) {
      for (let i = 0; i < IDLE_FRAME_COUNT; i++) {
        const img = new Image();
        img.src = idleFrameSrc(i);
      }
    } else {
      for (let i = 0; i < FRAME_COUNT; i++) {
        const img = new Image();
        img.src = frameSrc(i);
      }
    }
  }, [isIdle, isAnimated]);

  // rAF-driven frame cycling
  // idle: loops 63 dedicated idle frames
  // other active states: loops all 0-150 loading frames
  useEffect(() => {
    // The frame restarts only when the loop itself changes (state, speed),
    // never on a window resume, which carries on from where it stopped.
    const loopKey = `${isAnimated}|${isIdle}|${fps}|${frameStep}`;
    if (loopKeyRef.current !== loopKey) { loopKeyRef.current = loopKey; setFrame(0); }
    if (!isAnimated || fps === 0) return;
    // Hidden or inactive window: no rAF at all.
    if (pausable && !windowActive) return;
    const interval = 1000 / fps;
    const count = isIdle ? IDLE_FRAME_COUNT : FRAME_COUNT;
    const step = Math.max(1, Math.floor(frameStep));
    // Wrap on a whole multiple of the step so a stepped loop keeps landing on
    // the same frames every pass instead of drifting onto the off-phase ones.
    const cycle = step === 1 ? count : count - (count % step);
    const tick = (now: number) => {
      if (now - lastTime.current >= interval) {
        setFrame(f => (f + step) % cycle);
        lastTime.current = now;
      }
      rafRef.current = requestAnimationFrame(tick);
    };
    lastTime.current = performance.now();
    rafRef.current = requestAnimationFrame(tick);
    return () => { if (rafRef.current) cancelAnimationFrame(rafRef.current); };
  }, [isAnimated, isIdle, fps, frameStep, windowActive, pausable]);

  const src = isAnimated
    ? (isIdle ? idleFrameSrc(frame) : frameSrc(frame))
    : asset('mobius/logo.webp');

  // size = height; width derives from natural aspect ratio of the active frame set
  const aspect = isIdle ? IDLE_ASPECT : ASPECT;
  const height = size;
  const width = Math.round(size * aspect);

  const glowOpacity = state === 'sleeping' ? 0 : effectiveGlow * 0.45;
  const glowSize = Math.round(size * 0.4);

  return (
    <div className={className} style={{
      position: 'relative', width, height,
      flexShrink: 0, display: 'inline-block',
    }}>
      {/* Glow: radial gradient behind the image, no rectangular edges */}
      {glowOpacity > 0 && (
        <div style={{
          position: 'absolute',
          top: '50%', left: '50%',
          width: size, height: size,
          transform: 'translate(-50%, -50%)',
          borderRadius: '50%',
          background: `radial-gradient(circle, rgba(0,213,255,${glowOpacity}) 0%, transparent 70%)`,
          filter: `blur(${glowSize}px)`,
          pointerEvents: 'none',
        }} />
      )}
      <img
        src={src}
        width={width}
        height={height}
        style={{
          position: 'relative',
          display: 'block',
          objectFit: 'contain',
          opacity: state === 'sleeping' ? 0.35 : 1,
          willChange: isAnimated ? 'contents' : undefined,
        }}
        alt="Permagent"
        draggable={false}
      />
    </div>
  );
});
