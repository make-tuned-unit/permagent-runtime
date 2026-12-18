// Floating Henry: his full-body avatar floating over the desktop, with a small
// frosted pill beneath (chat, voice). Rendered in its own transparent Tauri
// window (view=float). Mirror only: it reads the live feed and sends commands
// back through lib/voiceHandoff, so there is no second voice socket and no
// daemon token here. It renders ON DEMAND: <= 30 fps while Henry listens or
// speaks, otherwise one still frame and no rAF at all, and nothing while the
// main window has the widget hidden (the window is hidden, not destroyed).
import { Component, Suspense, useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { Canvas, useThree } from '@react-three/fiber';
import * as THREE from 'three';
import { useGLTF } from '@react-three/drei';
import { FiMessageSquare, FiMic, FiMicOff, FiX } from 'react-icons/fi';
import { Glass } from './components/common/Glass';
import { extendForumLoader } from './components/world/forum/forumGltf';
import {
  agentKitUrl, buildHeroRobot, disposeHeroRobot, heroProportions, setHeroEyeMaterial,
} from './components/world/forum/heroRobot';
import { createFloatLoop, createFloatPositionTracker, floatAnimating, floatVoiceView, saveFloatPos } from './lib/floatHenry';
import { readFloatVoiceError, readLiveConversation, requestFloatChat, requestFloatClose, requestFloatReady, requestVoiceEnd, requestVoiceStart } from './lib/voiceHandoff';
import { getReduceMotion, space } from './styles/tokens';
import { useTheme } from './styles/useTheme';

interface Feed { state: string | null; level: number }

/** The CURRENT Henry: the same hero kit GLB and builder World renders at the Commons Table. */
function HenryBody({ feed, reduce, active, onModelReady }: { active: boolean; feed: React.MutableRefObject<Feed>; reduce: boolean; onModelReady: () => void }) {
  const { advance } = useThree();
  const { scene } = useGLTF(agentKitUrl(), false, false, extendForumLoader);
  const owned = useMemo(() => {
    const robot = buildHeroRobot(scene, 'henry');
    setHeroEyeMaterial(robot, 'henry', false, 'idle');
    robot.seatedBody.visible = false;
    return robot;
  }, [scene]);
  useEffect(() => () => disposeHeroRobot(owned), [owned]);

  const draw = useCallback((now: number) => {
    const s = feed.current.state;
    const moving = floatAnimating(s, reduce);
    const sec = now / 1000;
    const lvl = s === 'playing' ? Math.min(1, feed.current.level) : 0;
    // Still pose when idle. Listening or speaking: a slow breath and a lifted greeting arm.
    owned.object.position.y = moving ? Math.sin(sec * 1.4) * 0.008 : 0;
    owned.limbs.forEach((limb, i) => {
      if (limb && i < 2) limb.rotation.x = moving ? -0.55 + Math.sin(sec * 2.4 + i * Math.PI) * 0.05 : 0;
    });
    owned.mouth.scale.set(0.055 + lvl * 0.02, 0.004 + lvl * 0.03, 0.013);
    advance(now / 1000, true);
  }, [advance, feed, reduce, owned]);

  const loop = useMemo(() => createFloatLoop({
    raf: cb => requestAnimationFrame(cb), caf: id => cancelAnimationFrame(id), render: draw,
  }), [draw]);
  useEffect(() => () => loop.dispose(), [loop]);

  // Audio levels travel through the ref. Only a change of animation state
  // needs to start or stop the frame loop.
  useEffect(() => {
    loop.setActive(active, performance.now());
  }, [loop, active]);
  // Declared after the loop effect on purpose: the settled first frame has been
  // drawn by the time this runs, so the window is revealed onto a real picture.
  useEffect(() => { onModelReady(); }, [onModelReady]);

  const proportions = heroProportions('henry');
  return (
    <>
      <group scale={proportions}><primitive object={owned.object} dispose={null} /></group>
      <ambientLight intensity={1.0} />
      <directionalLight position={[2, 4, 3]} intensity={2.4} />
      <hemisphereLight args={['#ffffff', '#8a90a8', 0.6]} />
    </>
  );
}

class FloatModelBoundary extends Component<{ children: ReactNode }, { failed: boolean }> {
  state = { failed: false };
  static getDerivedStateFromError() { return { failed: true }; }
  render() { return this.state.failed ? null : this.props.children; }
}

/** Full-body fallback remains visible while the model loads or if WebGL fails. */
function HenrySilhouette() {
  return (
    <div className="float-fallback" role="img" aria-label="Full-body agent avatar">
      <div className="fallback-henry__head"><span /><span /></div>
      <div className="fallback-henry__torso"><i /><i /></div>
      <div className="fallback-henry__arm fallback-henry__arm--left" />
      <div className="fallback-henry__arm fallback-henry__arm--right" />
      <div className="fallback-henry__leg fallback-henry__leg--left" />
      <div className="fallback-henry__leg fallback-henry__leg--right" />
    </div>
  );
}

export default function FloatWidgetApp() {
  const theme = useTheme();
  const [systemReduceMotion, setSystemReduceMotion] = useState(getReduceMotion);
  const reduce = theme.reduceMotion || systemReduceMotion;
  const feed = useRef<Feed>({ state: null, level: 0 });
  const [state, setState] = useState<string | null>(null);
  const [voiceActive, setVoiceActive] = useState(false);
  const [voiceError, setVoiceError] = useState<string | null>(null);
  // `shown` is the host's word and starts false: the widget announces it is
  // ready but stays invisible until the host reveals it (`henry-float-enter`),
  // and only if the owner still wants it by then. The host hides the native
  // window after the exit transition and shows it again on the next open. While not shown, the widget
  // runs no frame loop and no polling.
  const [shown, setShown] = useState(false);
  const [exiting, setExiting] = useState(false);
  const [modelReady, setModelReady] = useState(false);
  const [fallbackReady, setFallbackReady] = useState(false);
  const onModelReady = useCallback(() => setModelReady(true), []);
  // Ready to announce once the first frame is drawn, or after a grace period so a
  // failed model still shows the silhouette fallback instead of nothing.
  const [listening, setListening] = useState(false);
  const frameReady = modelReady || fallbackReady;
  useEffect(() => {
    const id = window.setTimeout(() => setFallbackReady(true), 3000);
    return () => window.clearTimeout(id);
  }, []);
  const readyToken = new URLSearchParams(window.location.search).get('readyToken');

  useEffect(() => {
    const query = window.matchMedia?.('(prefers-reduced-motion: reduce)');
    if (!query) return;
    const update = () => setSystemReduceMotion(query.matches);
    update();
    query.addEventListener?.('change', update);
    return () => query.removeEventListener?.('change', update);
  }, []);

  // The host waits for this token before treating the window as open. It is
  // sent only once the first frame (or the fallback) is on screen, so the
  // owner never sees an empty window.
  useEffect(() => {
    // Only once both host events can be heard, or a reveal could be lost.
    if (!readyToken || !frameReady || !listening) return;
    const id = window.setTimeout(() => requestFloatReady(readyToken), 30);
    return () => window.clearTimeout(id);
  }, [readyToken, frameReady, listening]);

  useEffect(() => {
    let off: (() => void) | undefined;
    let dead = false;
    void import('@tauri-apps/api/event').then(async ({ listen }) => {
      const offExit = await listen('henry-float-exit', () => {
        // Play the exit, then stop all work. The authorized main-window host
        // hides the native window once the CSS exit completes.
        setExiting(true);
        setShown(false);
      });
      const offEnter = await listen('henry-float-enter', () => { setExiting(false); setShown(true); });
      setListening(true);
      return () => { offExit(); offEnter(); };
    }).then(unlisten => { if (dead) unlisten(); else off = unlisten; }).catch(() => undefined);
    return () => { dead = true; off?.(); };
  }, []);

  useEffect(() => {
    for (const el of [document.documentElement, document.body, document.getElementById('root')]) {
      if (el) { el.style.background = 'transparent'; el.style.overflow = 'hidden'; }
    }
    document.documentElement.classList.add('float-widget');
  }, []);

  useEffect(() => {
    if (!shown) return;
    const sync = () => {
      const live = readLiveConversation('float');
      const err = readFloatVoiceError();
      feed.current = { state: live?.state ?? null, level: live?.level ?? 0 };
      setState(prev => (prev === feed.current.state ? prev : feed.current.state));
      setVoiceActive(prev => (prev === !!live ? prev : !!live));
      setVoiceError(prev => (prev === err ? prev : err));
    };
    sync();
    // Fast while a conversation is live so the ring and mouth track it; slow
    // when idle. A storage event wakes it at once where webviews deliver them.
    const id = window.setInterval(sync, voiceActive ? 150 : 500);
    window.addEventListener('storage', sync);
    return () => { window.clearInterval(id); window.removeEventListener('storage', sync); };
  }, [shown, voiceActive]);

  // Remember where the owner dropped it.
  useEffect(() => {
    let un: (() => void) | undefined;
    let dead = false;
    void import('@tauri-apps/api/window').then(async ({ getCurrentWindow }) => {
      const win = getCurrentWindow();
      const tracker = createFloatPositionTracker({
        read: async () => {
          // A move event's physical payload was converted using its event-time
          // scale, which may differ from a later scaleFactor() result. Pair a
          // fresh outer position with a stable before/after scale sample.
          for (let attempt = 0; attempt < 3; attempt++) {
            const before = await win.scaleFactor();
            const position = await win.outerPosition();
            const after = await win.scaleFactor();
            if (before === after) return { position, scaleFactor: after };
          }
          throw new Error('Display scale changed during position sampling');
        },
        save: saveFloatPos,
      });
      let offMoved: (() => void) | undefined;
      let offScale: (() => void) | undefined;
      try {
        offMoved = await win.onMoved(() => { void tracker.record(); });
        offScale = await win.onScaleChanged(() => { void tracker.record(); });
      } catch (error) {
        tracker.dispose(); offMoved?.(); offScale?.(); throw error;
      }
      if (dead) { tracker.dispose(); offMoved?.(); offScale?.(); }
      else un = () => { tracker.dispose(); offMoved?.(); offScale?.(); };
    }).catch(() => { /* not in Tauri (screenshots) */ });
    return () => { dead = true; un?.(); };
  }, []);

  const { ring, title: voiceTitle, label: voiceLabel } = floatVoiceView(voiceActive, state, voiceError);
  return (
    <div className="float-root" data-exiting={exiting ? 'true' : 'false'} data-shown={shown ? 'true' : 'false'} data-reduce={reduce ? 'true' : 'false'}>
      <style>{CSS}</style>
      <div
        className="float-stage"
        data-tauri-drag-region
      >
        {!modelReady && <HenrySilhouette />}
        <FloatModelBoundary>
        <Canvas
          frameloop="never"
          dpr={[1, 2]}
          gl={{ alpha: true, antialias: true, powerPreference: 'low-power' }}
          camera={{ position: [0, 1.0, 5.0], fov: 30 }}
          onCreated={({ camera, gl }) => { camera.lookAt(0, 0.95, 0); gl.setClearColor(new THREE.Color(0), 0); }}
          style={{ pointerEvents: 'none' }}
        >
          <Suspense fallback={null}><HenryBody feed={feed} reduce={reduce} active={shown && floatAnimating(state, reduce)} onModelReady={onModelReady} /></Suspense>
        </Canvas>
        </FloatModelBoundary>
      </div>
      <div data-tauri-drag-region style={{ margin: '6px 0 10px' }}>
        <Glass
          variant="control"
          r={999}
          padding={4}
          style={{ display: 'flex', alignItems: 'center', gap: space.xxs, color: theme.colors.text }}
        >
          <button type="button" className="float-btn" aria-label="Open the conversation in Permagent" onClick={requestFloatChat}>
            <FiMessageSquare aria-hidden="true" size={20} />
          </button>
          <span className="float-sep" aria-hidden />
          <button type="button" className="float-btn float-voice" data-ring={ring} data-live={state === 'recording' || state === 'playing' ? 'true' : 'false'} title={voiceTitle} aria-label={voiceLabel} onClick={voiceActive ? requestVoiceEnd : requestVoiceStart}>
            {voiceActive ? <FiMicOff aria-hidden="true" size={20} /> : <FiMic aria-hidden="true" size={20} />}
          </button>
          <span className="float-sep" aria-hidden style={{ marginLeft: space.md, marginRight: space.xs }} />
          <button type="button" className="float-btn" aria-label="Close the floating avatar" title="Close" onClick={requestFloatClose}>
            <FiX aria-hidden="true" size={18} />
          </button>
        </Glass>
      </div>
    </div>
  );
}

const CSS = `
.float-root{position:fixed;inset:0;display:flex;flex-direction:column;align-items:center;user-select:none;-webkit-user-select:none;transform-origin:100% 100%;animation:float-in var(--pa-dur-enter,250ms) var(--pa-ease-out,ease-out) both}
.float-root[data-reduce=true]{animation:float-fade .15s linear both}
.float-root[data-shown=false]{animation:none;opacity:0;pointer-events:none}
.float-root[data-exiting=true]{animation:float-out var(--pa-dur-exit,180ms) ease-in both;pointer-events:none}
.float-root[data-exiting=true][data-reduce=true]{animation:float-fade-out .15s linear both}
.float-stage{flex:1;width:100%;min-height:0;filter:drop-shadow(0 8px 10px rgba(0,0,0,.28))}
.float-fallback{position:absolute;inset:0;pointer-events:none;filter:drop-shadow(0 6px 9px rgba(0,0,0,.32))}
.float-fallback [class^=fallback-henry__]{position:absolute;box-sizing:border-box;background:linear-gradient(135deg,#fff7df,#d9cba9 58%,#a79b82);border:2px solid #746b5a}
.fallback-henry__head{left:34%;top:7%;width:32%;height:31%;border-radius:38% 38% 30% 30%;display:flex;align-items:center;justify-content:space-evenly;background:linear-gradient(#112c39,#183c49);border-color:#b8aa8d}
.fallback-henry__head span{width:8%;height:9%;border-radius:50%;background:#9dfaf1;box-shadow:0 0 7px #58d5d0}
.fallback-henry__torso{left:29%;top:37%;width:42%;height:34%;border-radius:23% 23% 16% 16%;display:flex;flex-direction:column;align-items:center;justify-content:center;gap:8%;}
.fallback-henry__torso i{width:34%;height:2px;background:#a38c60;border-radius:4px}
.fallback-henry__arm{top:39%;width:16%;height:32%;border-radius:99px;background:linear-gradient(135deg,#fff7df,#b9ab8f);}
.fallback-henry__arm--left{left:18%;transform:rotate(18deg)}.fallback-henry__arm--right{right:18%;transform:rotate(-18deg)}
.fallback-henry__leg{top:68%;width:17%;height:28%;border-radius:10px 10px 14px 14px;background:linear-gradient(135deg,#fff7df,#b9ab8f)}
.fallback-henry__leg--left{left:32%;transform:rotate(3deg)}.fallback-henry__leg--right{right:32%;transform:rotate(-3deg)}
.float-stage canvas{width:100%!important;height:100%!important}
.float-sep{width:1px;height:18px;background:currentColor;opacity:.28}
.float-btn{all:unset;box-sizing:border-box;width:40px;height:34px;border-radius:999px;display:grid;place-items:center;cursor:pointer;color:inherit;position:relative;transition:transform var(--pa-dur-press,100ms) var(--pa-ease-press,ease-out),background-color var(--pa-dur-press,100ms) ease-out}
.float-btn:hover{background:rgba(255,255,255,.14);background:color-mix(in srgb,currentColor 12%,transparent)}
.float-btn:active{transform:scale(.97)}
.float-root[data-reduce=true] .float-btn:active,.float-root[data-reduce=true] .float-voice[data-live=true]::after{transform:none;animation:none}
.float-btn:focus-visible{outline:2px solid #fff;outline-offset:1px}
.float-voice::after{content:"";position:absolute;inset:1px;border-radius:999px;border:2px solid transparent;pointer-events:none}
.float-voice[data-ring=listening]::after{border-color:#5eead4}
.float-voice[data-ring=thinking]::after{border-color:#fbbf24}
.float-voice[data-ring=error]::after{border-color:#FFB4A2}
.float-voice[data-ring=speaking]::after{border-color:#a78bfa}
.float-root[data-reduce=false] .float-voice[data-live=true]::after{animation:float-ring 1.4s ease-in-out infinite}
@keyframes float-ring{50%{opacity:.45}}
@keyframes float-in{from{opacity:0;transform:scale(.97)}to{opacity:1;transform:scale(1)}}
@keyframes float-fade{from{opacity:0}to{opacity:1}}
@keyframes float-out{to{opacity:0;transform:scale(.98)}}
@keyframes float-fade-out{to{opacity:0}}
`;
