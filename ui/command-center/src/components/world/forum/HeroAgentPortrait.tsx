import { useForumActivity } from './ForumActivity';
import { Canvas, useFrame, useThree } from '@react-three/fiber';
import { useGLTF } from '@react-three/drei';
import { Suspense, useEffect, useMemo, useRef, useState } from 'react';
import { textSize } from '../../../styles/tokens';
import { useCommandCenter } from '../../../lib/store';
import { useAgentRuntimeStates } from '../shared/agentStatus';
import { useForumReducedMotion } from './useForumReducedMotion';
import { GardenAssetBoundary } from './GardenAssetBoundary';
import { extendForumLoader } from './forumGltf';
import { useForumRetryGeneration } from './forumAssetRetry';
import { createAgentPose } from './agentPose';
import { stepFace } from './agentFace';
import { BEAT_MS } from './agentMotionTokens';
import { createSpeechDriver } from './agentSpeech';
import { MOUTH_SHAPES } from './mouthVisemes';
import { agentKitUrl, disposeHeroRobot, buildHeroRobot, heroProportions } from './heroRobot';

type PortraitSize = 'desk' | 'dock' | 'profile';

type PortraitProps = { id: string; reducedMotion: boolean; active: boolean; size: PortraitSize };

/** A brief greeting on wake. Only real playback keeps a settled portrait
 * rendering, and only for the orchestrator. */
function PortraitRobot({ id, reducedMotion, active, size }: PortraitProps) {
  const { scene } = useGLTF(agentKitUrl(), false, false, extendForumLoader);
  const invalidate = useThree(state => state.invalidate);
  const robot = useMemo(() => buildHeroRobot(scene, id), [scene, id]);
  const pose = useMemo(createAgentPose, [id]);
  const engine = useCommandCenter(s => id === 'henry' ? s.voiceEngine : null);
  const speech = useMemo(() => id === 'henry' ? createSpeechDriver() : null, [id, active]);
  const state = useAgentRuntimeStates().find(agent => agent.id === id);
  const authError = useCommandCenter(s => s.daemonAuthError);
  const hud = !authError && state?.source === 'daemon' ? state.hudState : 'idle';
  const elapsed = useRef(0);
  useEffect(() => () => disposeHeroRobot(robot), [robot]);
  useEffect(() => {
    if (!active) return;
    elapsed.current = 0;
    invalidate();
  }, [robot, reducedMotion, active, invalidate]);
  useEffect(() => { if (active) invalidate(); }, [hud, engine?.state, active, invalidate]);
  useFrame((_, delta) => {
    if (!active || !robot.head) return;
    const dt = Math.min(.05, delta);
    elapsed.current = reducedMotion ? .5 : Math.min(.5, elapsed.current + dt);
    const lift = Math.sin(elapsed.current * 2 * Math.PI);
    robot.head.rotation.z = .065 * lift;
    robot.head.rotation.x = -.045 * lift;
    const mouth = speech?.(dt, performance.now(), engine) ?? MOUTH_SHAPES.closed;
    pose.mouth.w = mouth.w;
    pose.mouth.h = mouth.h;
    const cue = hud === 'error' ? 'concerned'
      : engine?.state === 'playing' ? 'speaking'
      : engine?.state === 'recording' ? 'listening'
      : engine?.state === 'processing' ? 'thinking'
      : hud === 'working' ? 'focused'
      : !reducedMotion && elapsed.current * 1000 < BEAT_MS.ack ? 'greeting' : 'neutral';
    const blending = stepFace(pose.face, cue, dt, reducedMotion);
    robot.opticBinding?.updatePose(pose);
    if (elapsed.current < .5 || blending || engine?.state === 'playing' || mouth.h > MOUTH_SHAPES.closed.h + .0005) invalidate();
  });
  // Center the visor regardless of the character's height. The dock is a
  // close-up, while the profile leaves room for headwear and shoulders.
  const scale = heroProportions(id);
  const center = (robot.head?.position.y ?? 1.45) * scale[1];
  return <group scale={scale} position={[0, (size === 'dock' ? 0 : .026) - center, 0]}>
    <primitive object={robot.object} dispose={null} />
  </group>;
}

function PortraitScene(props: PortraitProps) {
  return <>
    <ambientLight intensity={1.35} />
    <directionalLight position={[-2.2, 3.2, 3.4]} intensity={2.4} color="#ffe2b8" />
    <directionalLight position={[2.4, 1.8, 2]} intensity={1.25} color="#b9d9ed" />
    <PortraitRobot {...props} />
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
  const attemptKey = `${id}:${useForumRetryGeneration()}:${agentKitUrl()}`;
  const [failedKey, setFailedKey] = useState<string | null>(null);
  const failed = failedKey === attemptKey;
  const dimension = size === 'dock' ? 42 : size === 'profile' ? 112 : 220;
  return <div
    className={`hero-agent-portrait hero-agent-portrait-${size}`}
    data-testid="live-agent-portrait"
    aria-label={failed ? 'Portrait unavailable' : label}
    role={label ? 'img' : undefined}
    aria-hidden={label ? undefined : true}
  >
    {(visited || active) && <GardenAssetBoundary key={attemptKey} onFailure={() => setFailedKey(attemptKey)} fallback={<div className="agent-portrait-fallback" style={{ width: dimension, height: size === 'dock' ? 42 : size === 'profile' ? 136 : 260, display: 'grid', placeContent: 'center', textAlign: 'center', fontSize: textSize.micro, color: 'var(--forum-muted)' }}><span aria-hidden="true">◇</span>{size !== 'dock' && <span>Portrait unavailable</span>}</div>}><Canvas
      frameloop={active ? 'demand' : 'never'}
      dpr={[1, 1.5]}
      camera={{ position: [0, .06, 3.2], fov: size === 'dock' ? 15 : 21, near: .1, far: 20 }}
      gl={{ alpha: true, antialias: true }}
      style={{ width: dimension, height: size === 'dock' ? 42 : size === 'profile' ? 136 : 260, background: 'transparent' }}
    >
      {/* Keep a slow or stalled kit inside this Canvas: R3F rethrows an uncaught
          suspension to the DOM tree, and the nearest boundary there is the World
          route's, which would replace the whole World and its Retry. */}
      <Suspense fallback={null}><PortraitScene size={size} id={id} reducedMotion={reducedMotion} active={active} /></Suspense>
    </Canvas></GardenAssetBoundary>}
  </div>;
}
