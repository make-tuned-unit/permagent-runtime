import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, expect, it, vi } from 'vitest';
import {
  createFloatLoop, createFloatWindowController, createFloatPositionTracker, FLOAT_FPS, FLOAT_LABEL, FLOAT_WINDOW, floatAnimating, floatFrameDue, floatRing, floatVoiceView, shouldFloat, observesWorldForVoiceSession, getFloatMode, setFloatMode, subscribeFloatMode, placeFloatWindow,
} from './floatHenry';

const base = { enabled: true, voiceLive: true, phase: 'world_seated' as const, windowHidden: false };

describe('when the widget shows and hides', () => {
  it('keeps the explicitly pinned Henry visible while voice is idle outside World', () => {
    expect(shouldFloat({ ...base, mode: 'pinned', voiceLive: false, worldVisible: false })).toBe(true);
    expect(shouldFloat({ ...base, mode: 'pinned', voiceLive: false, worldVisible: true })).toBe(false);
  });
  it('stays hidden while Henry is seated in a visible World', () => {
    expect(shouldFloat(base)).toBe(false);
  });
  it('shows when the owner has left World with voice live', () => {
    expect(shouldFloat({ ...base, phase: 'away' })).toBe(true);
  });
  it('shows when the main window is hidden or minimised, even in World', () => {
    expect(shouldFloat({ ...base, windowHidden: true })).toBe(true);
  });
  it('closes when voice ends, on return to World, or when disabled', () => {
    expect(shouldFloat({ ...base, phase: 'away', voiceLive: false })).toBe(false);
    expect(shouldFloat({ ...base, phase: 'returning', windowHidden: true })).toBe(false);
    expect(shouldFloat({ ...base, phase: 'away', enabled: false })).toBe(false);
  });
  it('tracks actual World visibility for live dock voice even without a seated conversation', () => {
    // Chat-started dock voice becomes World-associated after visiting World.
    expect(observesWorldForVoiceSession(true, false)).toBe(false);
    expect(observesWorldForVoiceSession(true, true)).toBe(true);
    expect(observesWorldForVoiceSession(false, true)).toBe(false);
    expect(shouldFloat({ ...base, worldSession: true, worldVisible: false })).toBe(true);
    expect(shouldFloat({ ...base, worldSession: true, worldVisible: true })).toBe(false);
    expect(shouldFloat({ ...base, worldSession: true, worldVisible: true, windowHidden: true })).toBe(true);
    expect(shouldFloat({ ...base, worldSession: true, worldVisible: false, voiceLive: false })).toBe(false);
  });
  it('closes over overlays and same-workspace tool switches, without catching unrelated voice', () => {
    // ForumView's active signal is false for Settings/Skills overlays, hidden
    // workspace tabs and collapsed/non-visible World panels.
    expect(shouldFloat({ ...base, worldSession: true, worldVisible: false })).toBe(true);
    expect(shouldFloat({ ...base, worldSession: true, worldVisible: true })).toBe(false);
    // An unrelated voice session never observed the World and does not float
    // merely because the user changes tools in the same window.
    expect(shouldFloat({ ...base, worldSession: false, worldVisible: false })).toBe(false);
  });
  it('reconciles open/close races and unmount with stubbed native window operations', async () => {
    let finishOpen!: () => void;
    const opened = new Promise<void>(resolve => { finishOpen = resolve; });
    const events: string[] = [];
    const controller = createFloatWindowController({
      open: async () => { events.push('open-start'); await opened; events.push('open-end'); },
      close: async () => { events.push('close'); },
      active: v => events.push(`active:${v}`),
    });
    const opening = controller.setWanted(true);
    await Promise.resolve();
    const closing = controller.setWanted(false);
    finishOpen();
    await Promise.all([opening, closing]);
    expect(events).toEqual(['open-start', 'open-end', 'active:false', 'close', 'active:false', 'close']);

    events.length = 0;
    const unmounted = createFloatWindowController({ open: async () => { events.push('open'); }, close: async () => { events.push('close'); }, active: v => events.push(`active:${v}`) });
    await unmounted.setWanted(true);
    await unmounted.dispose();
    expect(events).toEqual(['open', 'active:true', 'active:false', 'close']);
  });
  it('survives StrictMode setup/cleanup/setup and recovers after close rejection', async () => {
    const events: string[] = [];
    let rejectClose = true;
    const controller = createFloatWindowController({
      open: async () => { events.push('open'); },
      close: async () => { events.push('close'); if (rejectClose) { rejectClose = false; throw new Error('temporary close failure'); } },
      active: v => events.push(`active:${v}`),
    });
    await controller.setWanted(true); // effect setup
    await controller.dispose(); // StrictMode cleanup
    await controller.setWanted(true); // replayed effect setup
    expect(events).toEqual(['open', 'active:true', 'active:false', 'close', 'open', 'active:true']);
    await controller.dispose();
    expect(events.slice(-2)).toEqual(['active:false', 'close']);
  });
  it('reopens after an in-flight cleanup close when a new effect owner appears', async () => {
    const events: string[] = [];
    let finishClose!: () => void;
    const controller = createFloatWindowController({
      open: async () => { events.push('open'); },
      close: () => { events.push('close-start'); return new Promise<void>(resolve => { finishClose = () => { events.push('close-end'); resolve(); }; }); },
      active: v => events.push(`active:${v}`),
    });
    await controller.setWanted(true);
    const cleanup = controller.dispose();
    await Promise.resolve(); // allow the old owner's close to begin
    const setup = controller.setWanted(true);
    finishClose();
    await Promise.all([cleanup, setup]);
    expect(events).toEqual(['open', 'active:true', 'active:false', 'close-start', 'close-end', 'open', 'active:true']);
  });
});

describe('frame cap and idle stop', () => {
  it('animates only while listening (capturing) or speaking; not on hover, thinking or idle', () => {
    expect(floatAnimating('ready', false)).toBe(false);
    expect(floatAnimating('processing', false)).toBe(false);
    expect(floatAnimating('recording', false)).toBe(true);
    expect(floatAnimating('playing', false)).toBe(true);
    expect(floatAnimating('playing', true)).toBe(false); // Reduce Motion
  });
  it('caps at 30 fps', () => {
    expect(FLOAT_FPS).toBe(30);
    expect(floatFrameDue(16, 0)).toBe(false);
    expect(floatFrameDue(34, 0)).toBe(true);
  });
  it('runs frames at <= 30 fps while active and schedules nothing when idle', () => {
    const h: { pending: ((t: number) => void) | null } = { pending: null };
    let frames = 0;
    let rafCalls = 0;
    const loop = createFloatLoop({
      raf: cb => { h.pending = cb; rafCalls++; return 1; },
      caf: () => { h.pending = null; },
      render: () => { frames++; },
    });
    loop.setActive(true);
    for (let t = 0; t <= 1000; t += 8) h.pending?.(t); // 125 display ticks at 125 Hz
    expect(frames).toBeLessThanOrEqual(31);
    expect(frames).toBeGreaterThan(25);
    const before = rafCalls;
    loop.setActive(false, 1000);
    expect(loop.isRunning()).toBe(false);
    expect(h.pending).toBeNull();
    expect(rafCalls).toBe(before); // idle: no further scheduling, one still frame rendered
  });
  it('ring maps voice states', () => {
    expect(floatRing('recording')).toBe('listening');
    expect(floatRing('processing')).toBe('thinking');
    expect(floatRing('playing')).toBe('speaking');
    expect(floatRing(null)).toBe('idle');
  });
});

describe('window options and capabilities', () => {
  it('is transparent, undecorated, on top, out of the taskbar, non-activating, 200x260', () => {
    expect(FLOAT_WINDOW).toMatchObject({
      transparent: true, decorations: false, alwaysOnTop: true, skipTaskbar: true,
      focus: false, focusable: false, width: 200, height: 260,
    });
  });
  it('the widget capability is minimal: no fs, shell, webview or window-create', () => {
    const cap = JSON.parse(readFileSync(
      resolve(__dirname, '../../../desktop/src-tauri/capabilities/float.json'), 'utf8')) as
      { windows: string[]; permissions: string[] };
    expect(cap.windows).toEqual([FLOAT_LABEL]);
    for (const p of cap.permissions) expect(p).toMatch(/^core:(event:allow-(un)?listen|window:allow-(start-dragging|scale-factor|outer-position))$/);
    expect(cap.permissions).toContain('core:window:allow-scale-factor');
    expect(cap.permissions).toContain('core:window:allow-outer-position');
    expect(cap.permissions.some(p => /fs|shell|webview|create|http/.test(p))).toBe(false);
  });
  it('the main capability does not grant the widget label', () => {
    const def = JSON.parse(readFileSync(
      resolve(__dirname, '../../../desktop/src-tauri/capabilities/default.json'), 'utf8')) as { windows: string[] };
    expect(def.windows).not.toContain(FLOAT_LABEL);
    expect(def.windows.some(w => w === '*' )).toBe(false);
  });
});

describe('float placement across monitor scales', () => {
  // Tauri Monitor JSON: position/size/workArea are physical; scaleFactor is
  // the monitor's logical-to-physical conversion factor.
  const retina = {
    position: { x: 0, y: 0 }, size: { width: 2880, height: 1800 },
    workArea: { position: { x: 0, y: 48 }, size: { width: 2880, height: 1752 } }, scaleFactor: 2,
  };
  const externalLeft = {
    position: { x: -1920, y: 0 }, size: { width: 1920, height: 1080 },
    workArea: { position: { x: -1920, y: 0 }, size: { width: 1920, height: 1040 } }, scaleFactor: 1,
  };
  const externalRight = {
    position: { x: 1440, y: 0 }, size: { width: 1920, height: 1080 },
    workArea: { position: { x: 1440, y: 0 }, size: { width: 1920, height: 1040 } }, scaleFactor: 1,
  };

  it('converts a saved physical Retina location with that screen scale and clamps to its work area', () => {
    expect(placeFloatWindow({ x: 2600, y: 1200, scaleFactor: 2 }, [retina], retina)).toEqual({
      monitor: retina, x: 1240, y: 600,
    });
    expect(placeFloatWindow({ x: 2800, y: 1700, scaleFactor: 2 }, [retina], retina)).toEqual({
      monitor: retina, x: 1240, y: 640,
    });
  });

  it('preserves a negative-coordinate external-display placement at its own DPI', () => {
    expect(placeFloatWindow({ x: -1800, y: 100, scaleFactor: 1 }, [retina, externalLeft], retina)).toEqual({
      monitor: externalLeft, x: -1800, y: 100,
    });
  });

  it('uses the stored monitor scale when physical coordinate ranges overlap', () => {
    // x=1600 is also a valid physical x on Retina, but this record came from
    // the 1x display at logical x=1600 to its right.
    expect(placeFloatWindow({ x: 1600, y: 100, scaleFactor: 1 }, [retina, externalRight], retina)).toEqual({
      monitor: externalRight, x: 1600, y: 100,
    });
  });

  it('keeps legacy positions usable and resolves ambiguous legacy coordinates on the active display', () => {
    // Pre-scaleFactor records cannot distinguish these overlapping physical
    // ranges, so preserve their old main-window-relative interpretation.
    expect(placeFloatWindow({ x: 1600, y: 100 }, [retina, externalRight], retina)).toEqual({
      monitor: retina, x: 800, y: 50,
    });
    expect(placeFloatWindow({ x: 1600, y: 100 }, [retina, externalRight], externalRight)).toEqual({
      monitor: externalRight, x: 1600, y: 100,
    });
  });

  it('moves a disconnected display position into the active main display work area', () => {
    expect(placeFloatWindow({ x: 9000, y: 5000, scaleFactor: 1 }, [retina], retina, 200, 260, { x: 200, y: 200 })).toEqual({
      monitor: retina, x: 200, y: 200,
    });
    expect(placeFloatWindow({ x: 9000, y: 5000, scaleFactor: 1 }, [retina], retina)).toEqual({
      monitor: retina, x: 1208, y: 608,
    });
  });

  it('uses the active display when no remembered position exists and clamps the initial position', () => {
    expect(placeFloatWindow(null, [retina, externalLeft], externalLeft, 200, 260, { x: -3000, y: 900 })).toEqual({
      monitor: externalLeft, x: -1920, y: 780,
    });
  });

  it('keeps the widget at the work-area origin when a display is smaller than the widget', () => {
    const tiny = {
      position: { x: 0, y: 0 }, size: { width: 160, height: 160 },
      workArea: { position: { x: 0, y: 0 }, size: { width: 120, height: 100 } }, scaleFactor: 1,
    };
    expect(placeFloatWindow(null, [tiny], tiny, 200, 260, { x: -40, y: -40 })).toEqual({ monitor: tiny, x: 0, y: 0 });
  });

  it('resamples physical position across scale changes and ignores stale or disposed reads', async () => {
    const saved: Array<{ x: number; y: number; scale?: number }> = [];
    let resolveFirst!: (sample: { position: { x: number; y: number }; scaleFactor: number }) => void;
    let call = 0;
    const tracker = createFloatPositionTracker({
      read: () => {
        call++;
        if (call === 1) return new Promise(resolve => { resolveFirst = resolve; });
        if (call === 2) return Promise.resolve({ position: { x: 200, y: 200 }, scaleFactor: 1 });
        return Promise.reject(new Error('native read failed'));
      },
      save: (position, scale) => saved.push({ ...position, scale }),
    });
    const first = tracker.record();
    const second = tracker.record();
    await second;
    resolveFirst({ position: { x: 100, y: 100 }, scaleFactor: 2 });
    await first;
    expect(saved).toEqual([{ x: 200, y: 200, scale: 1 }]);
    await tracker.record(); // rejected reads are swallowed and do not corrupt the latest saved pair
    expect(saved).toHaveLength(1);

    const scaleChanges: Array<{ x: number; y: number; scale?: number }> = [];
    let sampleIndex = 0;
    const samples = [
      { position: { x: 1000, y: 400 }, scaleFactor: 2 },
      { position: { x: 500, y: 200 }, scaleFactor: 1 },
    ];
    const scaleTracker = createFloatPositionTracker({
      read: async () => samples[sampleIndex++]!,
      save: (position, scale) => scaleChanges.push({ ...position, scale }),
    });
    await scaleTracker.record();
    await scaleTracker.record(); // same logical point, different backing scale
    expect(scaleChanges).toEqual([{ x: 1000, y: 400, scale: 2 }, { x: 500, y: 200, scale: 1 }]);

    let resolveAfterDispose!: (sample: { position: { x: number; y: number }; scaleFactor: number }) => void;
    const pendingTracker = createFloatPositionTracker({
      read: () => new Promise(resolve => { resolveAfterDispose = resolve; }),
      save: (position, scale) => saved.push({ ...position, scale }),
    });
    const pending = pendingTracker.record();
    pendingTracker.dispose();
    resolveAfterDispose({ position: { x: 300, y: 300 }, scaleFactor: 1 });
    await pending;
    expect(saved).toHaveLength(1);
  });
});

describe('the widget shows the same Henry as World', () => {
  const read = (rel: string) => readFileSync(resolve(__dirname, rel), 'utf8');
  it('uses the hero kit builder and URL that World uses, and no legacy Henry', () => {
    const widget = read('../FloatWidgetApp.tsx');
    const world = read('../components/world/forum/HeroGardenKit.tsx');
    // World: the same agentKitUrl (with its retry number) + buildHeroRobot(scene, id)
    expect(world).toMatch(/useGLTF\(agentKitUrl\(attempt\)/);
    expect(world).toMatch(/buildHeroRobot\(scene,id\)/);
    // Widget: the very same exports.
    expect(widget).toMatch(/useGLTF\(agentKitUrl\(\)/);
    expect(widget).toMatch(/buildHeroRobot\(scene, 'henry'\)/);
    expect(widget).toMatch(/from '\.\/components\/world\/forum\/heroRobot'/);
    // Legacy rig / armor / characters/henry.glb are gone.
    expect(widget).not.toMatch(/blenderArmor|createAgentRig|characters\/|roster/);
    expect(read('../components/world/forum/heroRobot.ts')).toMatch(/world\/garden-hero\/hero-kit-v3b\.glb/);
  });
  it('uses the shared motion tokens, press feedback and native transparency fallback', () => {
    const widget = read('../FloatWidgetApp.tsx');
    expect(widget).toMatch(/transform-origin:100% 100%/);
    expect(widget).toMatch(/from\{opacity:0;transform:scale\(\.97\)\}/);
    expect(widget).not.toMatch(/translate\(70px,90px\)|scale\(\.4\)/);
    expect(widget).toMatch(/\.float-btn:active\{transform:scale\(\.97\)/);
    expect(widget).toMatch(/import \{ Glass \} from '\.\/components\/common\/Glass'/);
    expect(widget).toMatch(/<Glass[\s\S]*variant="control"[\s\S]*r=\{999\}[\s\S]*padding=\{4\}/);
    expect(widget).toMatch(/FiMessageSquare[\s\S]*FiMic/);
    expect(widget).not.toMatch(/<svg\b|backdropFilter|WebkitBackdropFilter|backdrop-filter/);
    expect(read('../components/common/Glass.tsx')).toMatch(/glassSurface\(glass\[variant\], reduceTransparency\)/);
    expect(widget).toMatch(/float-out[\s\S]*scale\(\.98\)/);
    expect(widget).toMatch(/prefers-reduced-motion: reduce[\s\S]*addEventListener/);
  });
  it('uses the async window controller and exit event before native close', () => {
    const host = read('../components/voice/FloatHenryHost.tsx');
    const widget = read('../FloatWidgetApp.tsx');
    expect(host).toMatch(/createFloatWindowController/);
    expect(host).toMatch(/emit\('henry-float-exit'\)/);
    expect(host).toMatch(/setTimeout\(resolve, 190\)/);
    expect(widget).toMatch(/listen\('henry-float-exit'/);
    expect(widget).toMatch(/setExiting\(true\)/);
    expect(widget).toMatch(/data-exiting=true/);
  });
});

describe('live float preference synchronization', () => {
  it('updates an open Appearance choice when the widget unpins Henry', () => {
    const values = new Map<string, string>();
    vi.stubGlobal('localStorage', {
      getItem: (key: string) => values.get(key) ?? null,
      setItem: (key: string, value: string) => values.set(key, String(value)),
    });
    vi.stubGlobal('window', new EventTarget());
    setFloatMode('pinned');
    let settingsSelection = getFloatMode();
    const unsubscribe = subscribeFloatMode(() => { settingsSelection = getFloatMode(); });
    // Widget's unpin command is consumed by FloatHenryHost, which changes the
    // shared preference while Settings remains mounted.
    setFloatMode('voice-only');
    expect(settingsSelection).toBe('voice-only');
    unsubscribe();
    vi.unstubAllGlobals();
  });
});

describe('floatVoiceView', () => {
  it('keeps the fault visible while voice is live and errored, and the button still ends voice', () => {
    const v = floatVoiceView(true, 'error', 'Mic lost');
    expect(v.ring).toBe('error');
    expect(v.title).toBe('Mic lost');
    expect(v.label).toBe('End voice (Mic lost)');
  });
  it('ignores a stale fault while a live session is healthy', () => {
    const v = floatVoiceView(true, 'ready', 'old');
    expect(v).toEqual({ ring: 'listening', title: undefined, label: 'End voice. Agent is listening' });
  });
  it('shows a stored fault on the idle start button', () => {
    const v = floatVoiceView(false, null, 'No mic');
    expect(v.ring).toBe('error');
    expect(v.label).toBe('Start voice (No mic)');
  });
});
