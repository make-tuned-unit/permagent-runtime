import { useForumActivity } from './ForumActivity';
import { Canvas, useFrame, useThree } from '@react-three/fiber';
import { useGLTF } from '@react-three/drei';
import { Suspense, useEffect, useMemo, useRef, useState } from 'react';
import { textSize } from '../../../styles/tokens';
import { useForumReducedMotion } from './useForumReducedMotion';
import { GardenAssetBoundary } from './GardenAssetBoundary';
import { extendForumLoader } from './forumGltf';
import { useForumRetryGeneration } from './forumAssetRetry';
import { disposeHeroRobot, buildHeroRobot, HERO_KIT_URL, heroProportions } from './heroRobot';

type PortraitSize = 'desk' | 'dock' | 'profile';

/** Budget triage 2026-11-30: each portrait owns a WebGL context and used to redraw
 * the 56 k-triangle robot every 100 ms for an idle head drift nobody asked for.
 * It now renders on demand only: when the portrait wakes or its state changes
 * (agent, reduced motion, visibility) and while the head is still easing to a
 * small yaw chosen on wake. In demand mode the R3F clock barely advances while
 * idle, so that yaw is effectively the same few degrees each time rather than a
 * live sample of the old sway. A static portrait costs no frames. */
function PortraitRobot({ id, reducedMotion, active }: { id: string; reducedMotion: boolean; active: boolean }) {
  const { scene } = useGLTF(HERO_KIT_URL, false, false, extendForumLoader);
  const invalidate = useThree(state => state.invalidate);
  const clock = useThree(state => state.clock);
  const robot = useMemo(() => buildHeroRobot(scene, id), [scene, id]);
  const target = useRef(0);
  useEffect(() => () => disposeHeroRobot(robot), [robot]);
  useEffect(() => {
    if (!active) return;
    target.current = reducedMotion ? 0 : Math.sin((clock?.elapsedTime ?? performance.now() / 1000) * .3) * .12;
    invalidate();
  }, [robot, reducedMotion, active, clock, invalidate]);
  useFrame((_, delta) => {
    if (!robot.head) return;
    const remaining = target.current - robot.head.rotation.y;
    if (reducedMotion) robot.head.rotation.y = target.current;
    else robot.head.rotation.y += remaining * (1 - Math.exp(-delta * 4));
    if (Math.abs(target.current - robot.head.rotation.y) > 1e-3) invalidate();
    else robot.head.rotation.y = target.current;
  });
  return <group scale={heroProportions(id)} position={[0, -.92, 0]}>
    <primitive object={robot.object} dispose={null} />
  </group>;
}

function PortraitScene({ id, reducedMotion, active }: { id: string; reducedMotion: boolean; active: boolean }) {
  return <>
    <ambientLight intensity={1.35} />
    <directionalLight position={[-2.2, 3.2, 3.4]} intensity={2.4} color="#ffe2b8" />
    <directionalLight position={[2.4, 1.8, 2]} intensity={1.25} color="#b9d9ed" />
    <PortraitRobot id={id} reducedMotion={reducedMotion} active={active} />
  </>;
}

function useDocumentVisible() {
  const [visible, setVisible] = useState(() => typeof document === 'undefined' || !document.hidden);
  useEffect(() => {
    const update = () => setVisible(!document.hidden);
    document.addEventListener('visibilitychange', update);
    return () => document.removeEventListener('visibilitychange', update);
  }, []);
  return visible;
}

export function HeroAgentPortrait({ id, size, label }: { id: string; size: PortraitSize; label?: string }) {
  const pageVisible = useDocumentVisible();
  const hostActive = useForumActivity();
  const active = hostActive && pageVisible;
  const [visited, setVisited] = useState(false);
  useEffect(() => { if (active) setVisited(true); }, [active]);
  const reducedMotion = useForumReducedMotion();
  // A failure is latched per agent and per Retry World attempt: the boundary
  // below sits outside the stage Canvas, so only the retry generation resets it.
  const attemptKey = `${id}:${useForumRetryGeneration()}`;
  const [failedKey, setFailedKey] = useState<string | null>(null);
  const failed = failedKey === attemptKey;
  const dimension = size === 'dock' ? 28 : size === 'profile' ? 112 : 220;
  return <div
    className={`hero-agent-portrait hero-agent-portrait-${size}`}
    data-testid="live-agent-portrait"
    aria-label={failed ? 'Portrait unavailable' : label}
    role={label ? 'img' : undefined}
    aria-hidden={label ? undefined : true}
  >
    {(visited || active) && <GardenAssetBoundary key={attemptKey} onFailure={() => setFailedKey(attemptKey)} fallback={<div className="agent-portrait-fallback" style={{ width: dimension, height: size === 'dock' ? 28 : size === 'profile' ? 136 : 260, display: 'grid', placeContent: 'center', textAlign: 'center', fontSize: textSize.micro, color: 'var(--forum-muted)' }}><span aria-hidden="true">◇</span>{size !== 'dock' && <span>Portrait unavailable</span>}</div>}><Canvas
      frameloop={active ? 'demand' : 'never'}
      dpr={[1, 1.5]}
      camera={{ position: [0, .88, 3.2], fov: 31, near: .1, far: 20 }}
      gl={{ alpha: true, antialias: true }}
      style={{ width: dimension, height: size === 'dock' ? 28 : size === 'profile' ? 136 : 260, background: 'transparent' }}
    >
      {/* Keep a slow or stalled kit inside this Canvas: R3F rethrows an uncaught
          suspension to the DOM tree, and the nearest boundary there is the World
          route's, which would replace the whole World and its Retry. */}
      <Suspense fallback={null}><PortraitScene id={id} reducedMotion={reducedMotion} active={active} /></Suspense>
    </Canvas></GardenAssetBoundary>}
  </div>;
}
