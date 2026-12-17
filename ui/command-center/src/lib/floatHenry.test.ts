import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  createFloatLoop, createFloatWindowController, createFloatPositionTracker, FLOAT_FPS, FLOAT_LABEL, FLOAT_WINDOW, floatAnimating, floatFrameDue, floatRing, floatVoiceView, FLOAT_OPEN_KEY, floatWanted, getFloatOpen, setFloatOpen, subscribeFloatOpen, placeFloatWindow,
} from './floatHenry';

function stubStorage(initial: Record<string, string> = {}) {
  const values = new Map<string, string>(Object.entries(initial));
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => values.set(key, String(value)),
  });
  vi.stubGlobal('window', new EventTarget());
  return values;
}

describe('the owner-controlled open state', () => {
  afterEach(() => vi.unstubAllGlobals());
  it('starts closed for a fresh install and for every old non-pinned mode', () => {
    stubStorage();
    expect(getFloatOpen()).toBe(false);
    for (const mode of ['off', 'voice-only']) {
      stubStorage({ 'permagent.floatHenry.mode': mode });
      expect(getFloatOpen()).toBe(false);
    }
    stubStorage({ 'permagent.floatHenry': 'false' });
    expect(getFloatOpen()).toBe(false);
  });
  it('migrates the old pinned mode to open, once, and then ignores the old keys', () => {
    const values = stubStorage({ 'permagent.floatHenry.mode': 'pinned', 'permagent.floatHenry': 'true' });
    expect(getFloatOpen()).toBe(true);
    expect(values.get(FLOAT_OPEN_KEY)).toBe('true');
    setFloatOpen(false);
    values.set('permagent.floatHenry.mode', 'pinned');
    expect(getFloatOpen()).toBe(false);
  });
  it('persists the choice and notifies subscribers in the same window', () => {
    stubStorage();
    const seen: boolean[] = [];
    const off = subscribeFloatOpen(() => seen.push(getFloatOpen()));
    setFloatOpen(true);
    setFloatOpen(false);
    off();
    setFloatOpen(true);
    expect(seen).toEqual([true, false]);
    expect(getFloatOpen()).toBe(true);
  });
  it('shows only when open and World is not on screen', () => {
    expect(floatWanted(true, false)).toBe(true);
    expect(floatWanted(true, true)).toBe(false);
    expect(floatWanted(false, false)).toBe(false);
    expect(floatWanted(false, true)).toBe(false);
  });
  it('has no automatic visibility policy left: only the owner state decides', () => {
    const lib = readFileSync(resolve(__dirname, 'floatHenry.ts'), 'utf8');
    expect(lib).not.toMatch(/shouldFloat|windowHidden|observesWorld/);
    const host = readFileSync(resolve(__dirname, '../components/voice/FloatHenryHost.tsx'), 'utf8');
    expect(host).not.toMatch(/hasFocus|visibilitychange|addEventListener\('(focus|blur)'|voiceEngine|voicePresence/);
  });
});

describe('the window controller', () => {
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
  it('ends in the owner\'s last choice after rapid toggles, never opening twice at once', async () => {
    let live = 0;
    let maxLive = 0;
    let opens = 0;
    const events: string[] = [];
    const controller = createFloatWindowController({
      open: async () => { opens++; live++; maxLive = Math.max(maxLive, live); await Promise.resolve(); },
      close: async () => { live = Math.max(0, live - 1); },
      active: v => events.push(`active:${v}`),
    });
    const runs: Promise<void>[] = [];
    for (const want of [true, false, true, false, true, true, false, true]) runs.push(controller.setWanted(want));
    await Promise.all(runs);
    expect(maxLive).toBeLessThanOrEqual(1);
    expect(events[events.length - 1]).toBe('active:true');
    await controller.setWanted(false);
    expect(events[events.length - 1]).toBe('active:false');
    expect(live).toBe(0);
    expect(opens).toBeGreaterThan(0);
  });
  it('reports a failed open once and stays closed; a later open can succeed', async () => {
    let fail = true;
    const failed = vi.fn();
    const events: string[] = [];
    const controller = createFloatWindowController({
      open: async () => { if (fail) throw new Error('no window'); },
      close: async () => undefined,
      active: v => events.push(`active:${v}`),
      openFailed: failed,
    });
    await controller.setWanted(true);
    expect(failed).toHaveBeenCalledTimes(1);
    expect(events).toEqual(['active:false']);
    fail = false;
    await controller.setWanted(false);
    await controller.setWanted(true);
    expect(events[events.length - 1]).toBe('active:true');
    expect(failed).toHaveBeenCalledTimes(1);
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
  it('the main window may hide the widget; the widget may not hide itself', () => {
    const def = JSON.parse(readFileSync(
      resolve(__dirname, '../../../desktop/src-tauri/capabilities/default.json'), 'utf8')) as { permissions: string[] };
    expect(def.permissions).toContain('core:window:allow-hide');
    expect(def.permissions).toContain('core:window:allow-show');
    const cap = JSON.parse(readFileSync(
      resolve(__dirname, '../../../desktop/src-tauri/capabilities/float.json'), 'utf8')) as { permissions: string[] };
    expect(cap.permissions.some(p => /hide|close|show/.test(p))).toBe(false);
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
  it('uses the async window controller and exit event before a native hide', () => {
    const host = read('../components/voice/FloatHenryHost.tsx');
    const widget = read('../FloatWidgetApp.tsx');
    expect(host).toMatch(/createFloatWindowController/);
    expect(host).toMatch(/emit\('henry-float-exit'\)/);
    expect(host).toMatch(/emit\('henry-float-enter'\)/);
    expect(host).toMatch(/EXIT_MS = 190/);
    expect(host).toMatch(/win\.hide\(\)/);
    expect(host).toMatch(/existing\.show\(\)/);
    expect(host).not.toMatch(/win\??\.close\(\)\s*\}?\s*finally/);
    expect(widget).toMatch(/listen\('henry-float-exit'/);
    expect(widget).toMatch(/setExiting\(true\)/);
    expect(widget).toMatch(/data-exiting=true/);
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
