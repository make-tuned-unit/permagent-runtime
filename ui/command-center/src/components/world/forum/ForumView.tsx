import { useForumStartupStage } from './useForumStartupStage';
import { worldMark } from './worldMarks';
import { ForumActivity, ForumCanvasActivity } from './ForumActivity';
import { ForumLightingPreparation, clearForumLightingPreparation } from './ForumLightingPreparation';
import { useForumLightingReadiness } from './useForumLightingReadiness';
import { ForumStageBoundary, ForumStageReady, ForumRevealReady, ForumStageStatus, WORLD_READY_BUDGET_MS, WORLD_REVEAL_DEADLINE_MS, type ForumStageState } from './ForumStageStatus';
import { ForumProgramGate } from './ForumProgramGate';
import { ForumLoadingCover } from './ForumLoadingCover';
import { useKitPart, checkKitManifest } from './useKitPart';
import { useForumReducedMotion } from './useForumReducedMotion';
import { clearForumAsset, clearUnsettledForumAssets, useForumAssetHealth } from './forumAssetRetry';
import { useAppNavigationRequests, consumeNavigationRequest } from '../../../lib/appNavigationRequests';
import { HabitatScene, HabitatLighting, HabitatNavigation } from './HabitatScene';
import { OrchestratorConversation } from './OrchestratorConversation';
import { commandHabitatAgent } from './habitatMotion';
import { AgentTrail } from './AgentTrail';
import { WorldAppearance } from './WorldAppearance';
import { HabitatAgentDock } from './HabitatAgentDock';
import { HabitatOrrery } from './HabitatOrrery';
import { HABITAT_ARRIVAL, HABITAT_PLACES, HABITAT_START, ORCHESTRATOR_TABLE_SEAT, WATER_GARDEN_CAMERA } from './habitatLayout';
import { nextAgentFocus } from './agentFocus';
import { GardenAssetBoundary } from './GardenAssetBoundary';
import { HeroGardenDecor, HeroGardenAgents } from './HeroGardenKit';
import { FloatHenryToggle } from '../../voice/FloatHenryToggle';
import { HabitatLearning } from './HabitatLearning';
import { applyForumSurfaceMaterials } from './ForumSurfaceMaterials';
import { Suspense, useEffect, useMemo, useState, useCallback, useRef, useSyncExternalStore, type CSSProperties, type RefObject } from 'react';
import { Canvas, useFrame } from '@react-three/fiber';
import { AgXToneMapping, Mesh, NoColorSpace, PCFShadowMap, SRGBColorSpace, TextureLoader, type Texture } from 'three';
import { useGLTF } from '@react-three/drei';
import {
  applyCampusLightmaps,
  campusLightmapUrls,
  loadCampusLightmapManifest,
  type CampusLightmapManifest,
  type CampusLightmapTextures,
} from './bakedLightmaps';
import { ROSTER } from '../agents';
import { ForumAgents } from './ForumAgents';
import { ForumCapabilities } from './ForumCapabilities';
import { VaultBoundary } from '../areas/hall/BlenderVault';
import { useActiveGoals } from '../agents/goalActivity';
import { PerfSampler } from '../shared/perf';
import { Button } from '../../common/Button';
import { Tooltip } from '../../common/Tooltip';
import { useGlass } from '../../common/Glass';
import { CHAT_LAUNCHER_MARGIN } from '../../chat/ChatLauncher';

/** A ghost button is transparent, which over the 3D scene left "Show the desk",
 *  "Fly the skiff" and the hidden-card restore as bare text on the sky. Over the
 *  world they take the same backing as the HUD cards. */
const SCENE_BUTTON = { '--pa-btn-bg': 'var(--forum-bg)' } as CSSProperties;
import { useTheme } from '../../../styles/useTheme';
import { font, radius, space, type as typeRamp } from '../../../styles/tokens';
import { ENV, STATE } from '../shared/palette';
import { useAgentRuntimeStates } from '../shared/agentStatus';
import { useOrchestratorName } from '../shared/useOrchestratorName';
import type { ToolType } from '../../../lib/store';
import { DISTRICTS } from './districts';
import { ForumNavigation } from './ForumNavigation';
import './forum.css';
import { askFromForum } from './forumQuery';
import { ForumConversation } from './ForumConversation';
import { useSystemAppearance } from './useSystemAppearance';
import { useForumLighting } from './useForumLighting';
import { ForumLighting } from './ForumLighting';
import { FORUM_AGENT_PROFILES } from './agentProfiles';
import { ForumWalk } from './ForumWalk';
import { FORUM_ASSET_REVISION } from './assetRevision';
import { registerForumCollision } from './walkCollision';
import { ForumPeerPresence, MeshAgora, MeshAgoraControls } from './MeshAgora';
import { MeshRoomController } from './meshRoom';
import { ForumPostProcessing } from './ForumPostProcessing';
import { useCommandCenter } from '../../../lib/store';
import { PassportRoom, useAgoraIdentityRequest } from './passportRoom';
import { useAgoraMeeting } from './agoraMeeting';
import './agora.css';
import { ForumPassport } from './ForumPassport';
import { ForumPlaceRail } from './ForumPlaceRail';
import { useDismissible } from './useDismissible';
import { ForumAuthNotice } from './ForumAuthNotice';
import { HeroAgentPortrait } from './HeroAgentPortrait';
import { AgentDeskProfile } from './AgentDeskProfile';
import { ReaderDeskPanel } from './ReaderDeskPanel';
import { setWorldInstanceVisible, setWorldPanelOpen } from '../../../lib/floatHenryState';
import {
  acceptsAgentsKitManifestVersion,
  acceptsHeroKitManifestVersion,
  agentKitUrl,
  setAgentKitAttempt,
  withKitAttempt,
  agentsKitManifestUrl,
  HERO_KIT_URL,
  getWorldAgents,
  heroKitManifestUrl,
} from './heroRobot';

/**
 * Depth range, and why these two numbers matter more than they look.
 *
 * The camera used to run from the default near of 0.1 out to a far of 10000: a
 * 100,000:1 ratio across a 24-bit depth buffer. Depth precision is spent
 * logarithmically near the camera, so at that ratio two nearly-coplanar
 * surfaces — a path laid on a terrace, an inlay in the plaza — land on the same
 * depth value and the renderer picks a winner per frame per pixel. That is the
 * flashing on the ground: not a material bug, not shadow acne, but z-fighting.
 *
 * The far plane only has to contain the sky: the dome is radius 4800 and the
 * celestial bodies sit at 1080, so 6000 keeps every one of them and throws away
 * 4000 units of empty space. The near plane is bounded by walking: the walker's
 * body radius is 0.28m, so anything closer than that to the eye is already
 * inside a wall, and 0.25 stays just under it.
 *
 * Together that is 24,000:1 instead of 100,000:1 — four times the precision,
 * for nothing.
 */
/**
 * Exposure for the AgX view transform.
 *
 * The scene had no tone mapping set at all, which meant r3f's default of ACES
 * Filmic. ACES imparts a strong film response that reshapes saturated colours,
 * and the lagoon's teal is exactly the kind of colour it pushes toward
 * cyan-white — the island's most recognisable feature, altered by a default
 * nobody chose.
 *
 * AgX is the same view transform Blender has used by default since 4.0, and
 * Blender is now the lighting authority for this world (Unreal cannot bake
 * lighting on an Apple GPU — no DirectX, no DXR, and its light-build farm is
 * Windows-only). Matching it means what the Cycles bake looks like in Blender
 * is what the browser shows, which is worth more than any single look choice.
 * Grade back toward a warmer or punchier look with a LUT, not by picking a more
 * opinionated tone mapper.
 */
const FORUM_EXPOSURE = 1.0;

const FORUM_CAMERA_NEAR = 0.25;
const FORUM_CAMERA_FAR = 6000;

/** Remembers whether the Agent Desk is put away. */
const FORUM_DESK_KEY = 'permagent.forum.desk';
/** Remembers whether the place rail is open. */
const FORUM_RAIL_KEY = 'permagent.forum.rail';
import { ForumEnvironment } from './ForumEnvironment';
import { ForumFlight } from './ForumFlight';
import { ForumShips } from './ForumShips';
import { advanceForumSurfaceClock, releaseForumSurfaceClock, setForumWaterInfo } from './ForumSurfaceMaterials';
import { boundsVector, loadWaterInfo } from './waterInfo';
import { useHudPresence } from './useHudPresence';
import { gateApproachPoint, gardenGateApproach, gateLocalToWorld } from './meshPortal';
import { AgoraThreshold } from './AgoraThreshold';
import { GardenEscarpment } from './GardenEscarpment';

import { extendForumLoader } from './forumGltf';
import { FORUM_VISTA } from './vistaCamera';

const PREVIEW_HELP = 'Watch a local handoff. Nothing is sent.';
const AGORA_WALK_START = gateLocalToWorld([0,.72,1.2]);

const lessons = [
  ['A brief becomes a plan', 'An agent starts with your outcome, context and constraints. It chooses steps and tools. A useful brief also says what evidence would count as success.', 'Explain how you would turn a vague request such as "get my project ready to share" into a plan. List the missing context you would ask me for before taking action.'],
  ['Tools connect thought to action', 'A model proposes an action; a tool performs it. Tool inputs, results and errors are the evidence to inspect. A moving avatar alone does not prove work happened.', 'Describe the tools you would need to summarise this week\'s changes in one of my projects, what each can change, and where you would ask for my approval.'],
  ['Memory needs provenance', 'Stored context helps across sessions, but can be stale or wrong. Ask where a fact came from, when it was observed, and how to correct it.', 'Pick one thing you remember about me or my work. Say where it came from, when it was recorded, and how I can correct it.'],
  ['Completion needs evidence', 'A successful tool call is not always a successful job. Compare the result with your acceptance criteria and inspect the actual artifact or test result.', 'For a job such as "tidy my notes folder", propose acceptance criteria and the evidence you would return when it is complete.'],
];
const profiles: Record<string, string> = {
  henry: 'Your sovereign orchestrator — the leader you name. Discuss an outcome, clarify the scope, and decide which specialist should help.',
  librarian: 'Organizes and curates the Brain. Ask how a memory was formed, what supports it, and what needs updating.',
  reader: 'Reads documents and screenshots on this Mac (OCR, PDF, DOCX, text) into the Brain, so your orchestrator can answer questions from the document\'s text. It is a reading tool, not a background worker.',
  steward: 'Reviews repository hygiene and proposes maintenance. Distinguish a review from a change to your files.',
  watcher: 'Surfaces proactive observations. Inspect the source and timing of a nudge before acting on it.',
  strix: 'Examines your projects for security issues. Findings should include evidence and a bounded next step.',
  financier: 'Reads financial figures and their sources. Ask for calculations and assumptions rather than treating a forecast as certainty.',
  forecaster: 'Studies project trends and possible futures. Ask which observations would change a forecast.',
  polybot: 'A separate automated process with configured operating rules. Ask about its actual board status; its avatar cannot prove that the process is running.',
  picker: 'Compares candidates and ranks a shortlist. Ask about criteria, exclusions and the evidence behind a ranking.',
  growth_measurement: 'Evaluates whether an intervention helped. Ask about the baseline, observation window and competing explanations.',
  council: 'Brings several model perspectives to a shared brief, then produces a chaired report. Compare disagreement as well as consensus.',
};
function ForumAsset({ appearance }: { appearance: 'day' | 'night' }) {
  // The shipped GLB is meshopt-compressed; drei installs no decoder we want
  // (its Draco path fetches from a CDN), so both built-ins are off and
  // `extendForumLoader` supplies three's own MeshoptDecoder.
  const { scene } = useGLTF(`${import.meta.env.BASE_URL}world/solar-forum.glb?v=${FORUM_ASSET_REVISION}`, false, false, extendForumLoader);
  const copy = useMemo(() => {
    const clone = scene.clone(true);
    clone.traverse(o => { if (o instanceof Mesh) { o.receiveShadow = true; o.castShadow = true; o.raycast = () => {}; } });
    return clone;
  }, [scene]);
  const [baked, setBaked] = useState<{ manifest: CampusLightmapManifest; textures: CampusLightmapTextures } | null>(null);
  useEffect(() => applyForumSurfaceMaterials(copy), [copy]);
  useEffect(() => registerForumCollision(copy), [copy]);
  useEffect(() => {
    let cancelled = false;
    let owned: CampusLightmapTextures | null = null;
    const loader = new TextureLoader();
    const load = (url: string) =>
      new Promise<Texture>((resolve, reject) => loader.load(url, resolve, undefined, reject));
    void loadCampusLightmapManifest(import.meta.env.BASE_URL).then(async manifest => {
      if (cancelled || !manifest) return;
      const urls = campusLightmapUrls(import.meta.env.BASE_URL, manifest);
      try {
        const [day, night, ao] = await Promise.all([load(urls.day), load(urls.night), load(urls.ao)]);
        // glTF TEXCOORD_1 uses top-left origin, so UV2 textures disable flipY.
        day.flipY = false; day.colorSpace = SRGBColorSpace; day.needsUpdate = true;
        night.flipY = false; night.colorSpace = SRGBColorSpace; night.needsUpdate = true;
        ao.flipY = false; ao.colorSpace = NoColorSpace; ao.needsUpdate = true;
        if (cancelled) { day.dispose(); night.dispose(); ao.dispose(); return; }
        owned = { day, night, ao };
        setBaked({ manifest, textures: owned });
      } catch {
        // Optional campus lightmap absent or failed; keep unbaked surface shading.
      }
    });
    return () => {
      cancelled = true;
      if (owned) { owned.day.dispose(); owned.night.dispose(); owned.ao.dispose(); }
    };
  }, []);
  useEffect(() => {
    if (!baked) return;
    return applyCampusLightmaps(copy, baked.textures, appearance, baked.manifest);
  }, [copy, baked, appearance]);
  return <primitive object={copy} dispose={null} />;
}
function Fallback() {
  return <mesh rotation-x={-Math.PI / 2}><circleGeometry args={[21, 64]} /><meshStandardMaterial color={ENV.marble} /></mesh>;
}
// The app mounts every workspace at once and hides the inactive ones with
// `display: none` (App.tsx), so a World panel keeps its canvas mounted while
// another workspace is on screen. A zero-size box is the per-instance signal
// that this forum is not being shown: it covers workspace switches, the
// Settings/Skills overlays, a collapsed panel, and the pre-layout mount that
// would otherwise render at 0x0. Same approach as
// `world/atmosphere/useWorldVisibility`, with a guard so the component still
// works where ResizeObserver does not exist (jsdom, the standalone forum page
// in an old WebView) — there we assume on-screen rather than freeze the world.
function useOnScreen(ref: RefObject<HTMLElement | null>): boolean {
  const [onScreen, setOnScreen] = useState(typeof ResizeObserver === 'undefined');
  useEffect(() => {
    if (typeof ResizeObserver === 'undefined') return;
    const el = ref.current;
    if (!el) return;
    const observer = new ResizeObserver(entries => {
      const rect = entries[entries.length - 1].contentRect;
      setOnScreen(rect.width > 1 && rect.height > 1);
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [ref]);
  return onScreen;
}
/** Below this shell width, an open Agent desk stacks under the world instead
 *  of sitting beside it: with the chat dock open at 1280 (or 1024) the 370 px
 *  desk column left 318 px (62 px) of world and the HUD ran over itself. */
export const FORUM_NARROW_SHELL_PX = 720;

/** True while the forum's own box is narrower than `threshold` — the panel it
 *  lives in, not the window, so a docked chat shrinks it. No ResizeObserver
 *  (jsdom, old WebViews) means "not narrow": the side-by-side layout. */
function useNarrowShell(ref: RefObject<HTMLElement | null>, threshold: number): boolean {
  const [narrow, setNarrow] = useState(false);
  useEffect(() => {
    if (typeof ResizeObserver === 'undefined') return;
    const el = ref.current;
    if (!el) return;
    const observer = new ResizeObserver(entries => {
      const width = entries[entries.length - 1].contentRect.width;
      setNarrow(width > 1 && width < threshold);
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [ref, threshold]);
  return narrow;
}

/** The corner control that puts a card away. Small, quiet, always in the same
 *  place, and labelled for a screen reader with the card it closes. */
function DismissCard({ label, onDismiss }: { label: string; onDismiss: () => void }) {
  const { colors } = useTheme();
  return (
    <Button size="legacy"
      colors={colors}
      variant="bare"
      className="forum-card-dismiss"
      aria-label={`Hide ${label}`}
      onClick={onDismiss}
    >
      <span aria-hidden="true">×</span>
    </Button>
  );
}

/** Drives the shared water clock so the lagoon moves. One number per frame. */
function ForumWater() {
  useFrame((_, delta) => advanceForumSurfaceClock(delta));
  useEffect(() => releaseForumSurfaceClock, []);
  // The baked depth and shoreline, handed to the shared water uniforms. It can
  // arrive after the materials have compiled; they hold the uniform objects by
  // reference, so it reaches them without a recompile, and a build without a
  // bake simply never turns it on.
  useEffect(() => {
    let cancelled = false;
    void loadWaterInfo(import.meta.env.BASE_URL).then((info) => {
      if (cancelled || !info) return;
      setForumWaterInfo(info.texture, boundsVector(info.manifest), info.manifest.depthRange, info.manifest.shoreRange);
    });
    return () => {
      cancelled = true;
      setForumWaterInfo(null, boundsVector({ bounds: { minX: 0, maxX: 1, minZ: 0, maxZ: 1 } } as never), 14, 12);
    };
  }, []);
  return null;
}


/** Bottom inset of the World's right-hand HUD lane: clear of the floating chat
 *  pill when it is showing, otherwise the stylesheet's own 72px. */
export function forumRightLaneBottom(
  launcher: { width: number; height: number } | null,
): number {
  if (!launcher) return 72;
  return Math.max(72, Math.ceil(launcher.height) + 2 * CHAT_LAUNCHER_MARGIN);
}

type HabitatPreset = 'overview' | 'water';
const { position: bank, target: cascade } = WATER_GARDEN_CAMERA;
const WATER_WALK_START: [number, number, number] = [bank[0], 0, bank[2]];
const WATER_WALK_HEADING = Math.atan2(bank[0] - cascade[0], bank[2] - cascade[2]);

export function ForumView({ visible = true, onNavigate, onOpenGoal, onManageAgent, roomFactory }: { visible?: boolean; onNavigate?: (tool: ToolType) => void; onOpenGoal?: (projectId:string,id:string)=>void; onManageAgent?: (id:string)=>void; roomFactory?: () => MeshRoomController }) {
  const { colors, theme } = useTheme();
  const material = useGlass('glassHi');
  const systemAppearance = useSystemAppearance();
  const [lighting, setLighting] = useForumLighting();
  const requestedAppearance = lighting === 'system' ? systemAppearance : lighting;
  const light = useForumLightingReadiness(requestedAppearance);
  const appearance = light.appearance;
  const [compact, setCompact] = useState(() => new URLSearchParams(window.location.search).get('campus') !== '1');
  const [preset, setPreset] = useState<HabitatPreset | null>(null);
  const overview = preset === 'overview';
  const waterGarden = preset === 'water';
  const [overviewRevision, setOverviewRevision] = useState(0);
  const [directing,setDirecting]=useState<string|null>(null);
  const [follow,setFollow]=useState<string|null>(null);
  const [conversation,setConversation]=useState(false);
  // The garden decor and the agents load, fail and retry independently: a failed decor asset never
  // takes the agents away and the reverse. Neither falls back to the old characters.
  const worldAgents = useMemo(() => getWorldAgents(), []);
  // The URL each kit last asked for, so a retry cancels exactly that request.
  const decorUrl = useRef(HERO_KIT_URL);
  const decor = useKitPart(
    useCallback(() => checkKitManifest(heroKitManifestUrl(), acceptsHeroKitManifestVersion), []),
    { enabled: compact, onRetry: useCallback(() => clearForumAsset(decorUrl.current), []) },
  );
  const agents = useKitPart(
    useCallback(() => worldAgents === 'v4'
      ? checkKitManifest(agentsKitManifestUrl(), acceptsAgentsKitManifestVersion)
      : checkKitManifest(heroKitManifestUrl(), acceptsHeroKitManifestVersion), [worldAgents]),
    { enabled: compact, onRetry: useCallback(() => clearForumAsset(agentKitUrl()), []) },
  );
  decorUrl.current = withKitAttempt(HERO_KIT_URL, decor.urlAttempt);
  // Portraits and the Agora read the agent kit URL from here, so they share the garden's copy (idempotent).
  setAgentKitAttempt(agents.urlAttempt);
  const [architectureReady, setArchitectureReady] = useState(false);
  const [plantingReady, setPlantingReady] = useState(false);
  const architecturePrepared = useCallback(() => { setArchitectureReady(true); }, []);
  const plantingPrepared = useCallback(() => { setPlantingReady(true); }, []);
  const kitNoticeBase = agents.phase === 'failed' ? 'The agents could not load. Their controls remain available.'
    : decor.phase === 'failed' ? 'Some garden detail could not load. The walkable garden and agent controls remain available.' : '';
  const places = compact ? HABITAT_PLACES : DISTRICTS;
  // The agent wears the name its user gave it, everywhere. `useOrchestratorName`
  // reads that from the daemon; the store's `agentName` is the same name kept
  // live by `refreshIdentity`, and it is the one that survives when the identity
  // request itself fails — which is exactly when the desk was falling back to
  // the literal words "Your agent" and to the roster's placeholder "Agent".
  // 'Agent' is the store's own unset default, so it is treated as "not named
  // yet" rather than as a name.
  const storeAgentName = useCommandCenter((s) => s.agentName);
  // Null while the chat pill is hidden; see `forumRightLaneBottom`.
  const chatLauncherSize = useCommandCenter((s) => s.chatLauncherSize);
  const namedByUser = storeAgentName && storeAgentName !== 'Agent' ? storeAgentName : null;
  const configuredName = useOrchestratorName() ?? namedByUser;
  const [pageVisible, setPageVisible] = useState(!document.hidden);
  useEffect(() => { const change = () => setPageVisible(!document.hidden); document.addEventListener('visibilitychange', change); return () => document.removeEventListener('visibilitychange', change); }, []);
  const worldRef = useRef<HTMLElement>(null);
  const shellRef = useRef<HTMLElement>(null);
  const narrowShell = useNarrowShell(shellRef, FORUM_NARROW_SHELL_PX);
  const deskToggleRef = useRef<HTMLButtonElement>(null);
  const [walking,setWalking] = useState(false);
  const [interactionPrompt,setInteractionPrompt] = useState<string|null>(null);
  const onScreen = useOnScreen(worldRef);
  // `visible` is the host's own claim; `onScreen` is what the layout actually
  // gives this instance. Both must hold before the world renders or takes keys.
  const onPanel = visible && onScreen;
  const active = onPanel && pageVisible;
  const visibilityToken = useRef(Symbol('forum-world'));
  useEffect(() => {
    setWorldInstanceVisible(visibilityToken.current, active);
    return () => { setWorldInstanceVisible(visibilityToken.current, false); };
  }, [active]);
  const panelToken = useRef(Symbol('forum-world-panel'));
  useEffect(() => {
    setWorldPanelOpen(panelToken.current, onPanel);
    return () => { setWorldPanelOpen(panelToken.current, false); };
  }, [onPanel]);
  const [stageState, setStageState] = useState<ForumStageState>('loading');
  const [stageAttempt, setStageAttempt] = useState(0);
  const [revealed, setRevealed] = useState(false);
  const skippedFrames = useRef(0);
  // Ground, structures and planting belong to one layout: switching layout (or leaving the campus) starts them over.
  useEffect(() => { setHabitatReady(false); setArchitectureReady(false); setPlantingReady(false); }, [compact]);
  const [revealFrames, setRevealFrames] = useState(false);
  const stageReady = useCallback(() => { worldMark('stage-ready'); setStageState(state => state === 'failed' ? state : 'ready'); }, []);
  const stageFailed = useCallback(() => setStageState('failed'), []);
  const retryStage = useCallback(() => {
    // Without this the remounted Canvas re-throws the cached failure (or waits on the stalled request) and Retry never recovers.
    clearUnsettledForumAssets();
    decor.retry(); agents.retry();
    clearForumLightingPreparation(requestedAppearance); light.retry();
    setStageState('loading'); setHabitatReady(false); setArchitectureReady(false); setPlantingReady(false); setRevealed(false); setRevealFrames(false); setStageAttempt(n => n + 1);
  }, [decor.retry, agents.retry, light.retry, requestedAppearance]);
  // When the browser restores a lost context everything drawn into GPU targets (the baked environment, texture uploads)
  // is gone, so the World is rebuilt from the start behind the cover instead of being declared usable. Context losses
  // that keep coming (a few within half a minute) stop the rebuilding and leave the notice with Retry.
  const restoreTimes = useRef<number[]>([]);
  const stageRestored = useCallback(() => {
    const now = Date.now();
    restoreTimes.current = [...restoreTimes.current.filter(t => now - t < 30_000), now];
    if (restoreTimes.current.length > 2) return;
    retryStage();
  }, [retryStage]);
  useEffect(() => {
    if (!onPanel || !pageVisible || stageState !== 'loading') return;
    const timer = window.setTimeout(() => setStageState('slow'), WORLD_READY_BUDGET_MS);
    return () => window.clearTimeout(timer);
  }, [onPanel, pageVisible, stageState, stageAttempt]);
  // Truthful asset feedback: a request still pending after the ready budget is "still loading";
  // one that hit the asset deadline has failed and Retry World refetches it.
  const assetHealth = useForumAssetHealth();
  const [scenerySlow, setScenerySlow] = useState(false);
  useEffect(() => {
    if (assetHealth.pending === 0) { setScenerySlow(false); return; }
    const timer = window.setTimeout(() => setScenerySlow(true), WORLD_READY_BUDGET_MS);
    return () => window.clearTimeout(timer);
  }, [assetHealth.pending > 0]);
  // A scene shown by the deadline while the agents are still arriving says so, with a Retry, rather than looking finished.
  const lightingFinal = light.error && !light.slow;
  const lightingPending = light.pending || (light.error && !!light.slow);
  const lightingNotice = lightingFinal && !light.applied ? `Could not apply ${requestedAppearance} lighting.` : '';
  const kitNotice = kitNoticeBase || lightingNotice || (compact && revealed && agents.phase === 'loading' ? 'Still loading the agents. Their controls remain available.' : '');
  const sceneryNotice = kitNotice || (assetHealth.timedOut > 0 ? 'The World\u2019s scenery did not load. The walkable garden and agent controls remain available.' : scenerySlow && stageState === 'ready' ? 'Still loading the World\u2019s scenery\u2026' : '');
  const startupStage = useForumStartupStage(active, 4);
  useEffect(() => { if (startupStage > 0) worldMark(`stage-${startupStage}`); }, [startupStage]);
  const [habitatReady, setHabitatReady] = useState(false);
  const habitatPrepared = useCallback(() => { worldMark('ground'); setHabitatReady(true); }, []);
  // The scene is revealed once, when the ground, the structures, the planting, the lighting and the
  // agents all exist (or have finally failed, which the notice reports) and a frame showing them has
  // been drawn. Until then the cover hides the canvas, so nothing is ever seen half built.
  const kitSettled = decor.phase !== 'loading' && agents.phase !== 'loading';
  const sceneComplete = stageState === 'ready' && ((light.skyReady && light.environmentReady) || lightingFinal) && (!compact || (habitatReady && architectureReady && plantingReady && kitSettled));
  useEffect(() => { if (sceneComplete && revealFrames) { worldMark('revealed', { skipped: skippedFrames.current }); setRevealed(true); } }, [sceneComplete, revealFrames]);
  // A scene that is still incomplete after this long is shown as it is, with the notice and Retry, rather than kept behind the cover forever.
  useEffect(() => {
    if (!onPanel || !pageVisible || revealed) return;
    const timer = window.setTimeout(() => setRevealed(true), WORLD_REVEAL_DEADLINE_MS);
    return () => window.clearTimeout(timer);
  }, [onPanel, pageVisible, revealed, stageAttempt]);
  const [coverSlow, setCoverSlow] = useState(false);
  useEffect(() => {
    if (!onPanel || !pageVisible || revealed) { setCoverSlow(false); return; }
    const timer = window.setTimeout(() => setCoverSlow(true), WORLD_READY_BUDGET_MS * 2);
    return () => window.clearTimeout(timer);
  }, [onPanel, pageVisible, revealed, stageAttempt]);
  const reducedMotion = useForumReducedMotion();
  // Whatever the canvas hosts (place tags, labels) stays out of the tab order while the cover hides it.
  useEffect(() => {
    const host = worldRef.current?.querySelector('.forum-canvas');
    if (!host) return;
    if (revealed) host.removeAttribute('inert'); else host.setAttribute('inert', '');
  });
  // What the status box says while the cover is up.
  const coverState: ForumStageState = revealed ? stageState : stageState === 'failed' ? 'failed' : stageState === 'slow' || coverSlow ? 'slow' : 'loading';
  useEffect(() => {
    const store = useCommandCenter.getState();
    store.setWorldConversationActive(conversation && active);
    return () => {
      // Leaving World no longer pops the chat dock: the persistent voice orb
      // (VoicePresence) stands in while the voice session carries on.
      useCommandCenter.getState().setWorldConversationActive(false);
    };
  }, [conversation, active]);
  // Presence: a manual tab switch while talking is the same departure (fade
  // only, no narration), and coming back brings Henry home.
  const voiceLiveHere = useCommandCenter(s => !!s.voiceEngine && (s.voiceEngine.handsFree || !['idle', 'error'].includes(s.voiceEngine.state)));
  useEffect(() => {
    const st = useCommandCenter.getState();
    if (!active && conversation && voiceLiveHere) {
      st.dispatchVoicePresence({ type: 'depart', direction: 'right', fadeOnly: true, now: Date.now() });
      st.dispatchVoicePresence({ type: 'departed' });
    } else if (active) {
      st.dispatchVoicePresence({ type: 'return', now: Date.now() });
      const t = window.setTimeout(() => useCommandCenter.getState().dispatchVoicePresence({ type: 'returned' }), 300);
      return () => window.clearTimeout(t);
    }
  }, [active]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => {
    if (!conversation || !voiceLiveHere) useCommandCenter.getState().dispatchVoicePresence({ type: 'reset' });
  }, [conversation, voiceLiveHere]);
  const sitWithOrchestrator = () => {
    setSelected('henry'); setDeskOpen(false); setWalking(false); setFlying(false);
    setDirecting(null); setFollow(null); setAgoraOpen(false); setConversation(true);
    commandHabitatAgent('henry', [...ORCHESTRATOR_TABLE_SEAT], 'Joining you at the table');
    useCommandCenter.getState().closeChatDock();
  };
  const leaveTable = () => {
    useCommandCenter.getState().setWorldConversationActive(false);
    setConversation(false);
    setFocusAgent(null); setPreset(null); setDistrictId('commons');
  };

  // Keep the mounted walk and table camera across workspace returns. ForumWalk
  // releases its listeners/lock while inactive; the table's DOM controls below
  // unmount while hidden. Campus flight retains its existing exit behaviour.
  useEffect(() => { if (!active) setFlying(false); }, [active]);
  const [focusAgent, setFocusAgent] = useState<{id:string;revision:number}|null>(null);
  const exitWalk = useCallback(()=>{setWalking(false);setPreset('overview');setFocusAgent(null);setFollow(null);},[]);
  const framePreset = useCallback((next: HabitatPreset) => {
    setWalking(false); setFlying(false); setFollow(null); setDirecting(null); setFocusAgent(null); setPreset(next);
    // A repeated command restores the authored view after a manual orbit.
    setOverviewRevision(revision => revision + 1);
  }, []);
  const showOverview = useCallback(() => framePreset('overview'), [framePreset]);
  const inspectAgent = useCallback((id:string)=>{setSelected(id);setDeskOpen(true);setTab('meet');},[]);
  const [districtId, setDistrictId] = useState('commons');
  const district = places.find(d => d.id === districtId) ?? places[0];
  // The Mesh Agora — the antechamber beyond the gate. It is a branch of this
  // one Canvas, not a tool or a tab, and everything it claims about the Mesh
  // comes from `shared/meshStatus.ts`.
  const [agoraOpen, setAgoraOpen] = useState(false);
  const [agoraRoom, setAgoraRoom] = useState(() => roomFactory?.() ?? new MeshRoomController());
  const roomSnapshot = useSyncExternalStore(agoraRoom.subscribe, agoraRoom.getSnapshot, agoraRoom.getSnapshot);
  const roomConnected = roomSnapshot.phase === 'connected' && roomSnapshot.peerPresent;
  const showRoomControls = agoraOpen || roomSnapshot.phase !== 'idle';
  const [meshPrompt, setMeshPrompt] = useState(false);
  // Set when the walker is put down somewhere the selected district does not
  // imply — today only on the way back out of the Agora.
  const [walkFrom, setWalkFrom] = useState<[number,number,number]|null>(null);
  const districtStart = useMemo<[number,number,number]>(() => compact ? district.id === 'commons' ? [...HABITAT_START] : [district.position[0],district.position[1],district.position[2]+1.8] : district.id==='commons' ? [0,0,14] : district.id==='gallery' ? [2,4.32,-20] : district.id==='mesh' ? gateApproachPoint() : [district.position[0]+2,district.position[1],district.position[2]+5], [district,compact]);
  const walkStart = waterGarden ? WATER_WALK_START : walkFrom ?? districtStart;
  const walkHeading = agoraOpen || (!compact && district.id === 'mesh') ? Math.PI / 4 : waterGarden ? WATER_WALK_HEADING : 0;
  const enterMesh = useCallback(()=>{
    setMeshPrompt(false); setInteractionPrompt(null); setFlying(false); setConversation(false);
    setWalkStartOverride(null); setDirecting(null); setFollow(null); setFocusAgent(null); setPreset(null);
    if (agoraRoom.getSnapshot().phase === 'connected' && agoraRoom.getSnapshot().peerPresent) agoraRoom.setLocation('agora');
    else setAgoraRoom(new MeshRoomController());
    setAgoraOpen(true);
  },[agoraRoom]);
  const enterForumWithFriend = useCallback(()=>{
    agoraRoom.setLocation('forum');
    setMeshPrompt(false); setAgoraOpen(false); setDistrictId('mesh');
    setWalking(false); setFlying(false); setConversation(false); setDirecting(null); setFollow(null); setFocusAgent(null); setPreset(null);
    setWalkStartOverride(null); setWalkFrom(compact ? gardenGateApproach() : gateApproachPoint());
  },[agoraRoom,compact]);
  const returnToAgora = useCallback(()=>{
    agoraRoom.setLocation('agora');
    setMeshPrompt(false); setInteractionPrompt(null); setFlying(false); setConversation(false);
    setWalkStartOverride(null); setDirecting(null); setFollow(null); setFocusAgent(null); setPreset(null);
    setAgoraOpen(true);
  },[agoraRoom]);
  const [identityRequest, setIdentityRequest] = useState(0);
  const [wide, setWide] = useState(false);
  const [roomPanel, setRoomPanel] = useState<boolean | null>(null);
  const panelOpen = !agoraOpen || (roomPanel ?? (!narrowShell && !walking));
  useEffect(() => {
    if (!agoraOpen) { setRoomPanel(null); setWide(false); setIdentityRequest(0); }
  }, [agoraOpen]);
  const openIdentity = useCallback(() => {
    if (!agoraOpen) {
      if (roomConnected) returnToAgora();
      else enterMesh();
    }
    setWalking(false);
    setRoomPanel(true);
    setIdentityRequest(i => i + 1);
  }, [agoraOpen, roomConnected, returnToAgora, enterMesh]);
  useAgoraIdentityRequest(onPanel, openIdentity);
  const leaveMesh = useCallback(()=>{
    agoraRoom.leave();
    setMeshPrompt(false); setAgoraOpen(false); setDistrictId('mesh');
    // A fresh array each time, so ForumWalk's placement effect re-runs and puts
    // the walker back down on the spur in front of the ring.
    setWalkStartOverride(null); setWalkFrom(compact ? gardenGateApproach() : gateApproachPoint());
  },[agoraRoom,compact]);
  // A navigation exit changes this user's place while keeping a proven room
  // alive. Pending/unpaired invitations are discarded because they cannot
  // represent a shared presence yet. Explicit Disconnect remains in controls.
  const exitAgoraToForum = useCallback(()=>{
    const snapshot = agoraRoom.getSnapshot();
    if (snapshot.phase === 'connected' && snapshot.peerPresent) enterForumWithFriend();
    else leaveMesh();
  },[agoraRoom,enterForumWithFriend,leaveMesh]);
  // Escape leaves the Agora. While walking, ForumWalk owns Escape and calls the
  // same handler; this listener covers the overview (non-walking) case.
  useEffect(()=>{
    if (!active || !agoraOpen || walking) return;
    const key = (e: KeyboardEvent) => {
      if (e.code !== 'Escape' || e.defaultPrevented) return;
      // Let the shared tooltip consume the first Escape without leaving the room.
      const tip = shellRef.current?.querySelector('.agora-tools [aria-describedby]')?.getAttribute('aria-describedby');
      if (tip && document.getElementById(tip)?.getAttribute('role') === 'tooltip') return;
      e.preventDefault();
      exitAgoraToForum();
    };
    window.addEventListener('keydown',key);
    return ()=>window.removeEventListener('keydown',key);
  },[active,agoraOpen,walking,exitAgoraToForum]);
  // The user's selected Agora remains part of this mounted session. Its Escape
  // listener above, like the walk controller, only owns input while active.
  const style = { '--forum-bg': colors.bg, '--forum-panel': colors.surface, '--forum-inset': colors.inputBg,
    '--forum-text': colors.text, '--forum-muted': colors.textMuted, '--forum-border': colors.border,
    '--forum-accent': colors.cyan, '--forum-accent-soft': colors.cyanSoft, '--forum-ink': colors.textOnCyan,
    '--forum-elevated': colors.surfaceHi, '--forum-border-hi': colors.borderHi, '--forum-ribbon': colors.ribbonGradient,
    '--forum-thumb': colors.selectionThumb,
    '--forum-success': colors.success, '--forum-warning': colors.warning, '--forum-danger': colors.danger,
    '--forum-glass': material.background, '--forum-blur': material.backdropFilter ?? 'none', '--forum-shadow': material.boxShadow,
    '--forum-color-scheme': theme === 'silver' ? 'light' : 'dark',
    '--forum-mono': font.mono, '--forum-display': font.display, '--forum-body': font.body,
    '--forum-radius': `${radius.sm}px`, '--forum-space-xl': `${space.xl}px`, '--forum-space-xxl': `${space.xxl}px`, '--forum-space-xxxl': `${space.xxxl}px`, '--forum-space-huge': `${space.huge}px`, '--forum-idle': STATE.idle, '--forum-bronze': ENV.bronze,
  } as CSSProperties;
  function selectDistrict(id: string, explicitHumanSelection = true) {
    // A deliberate second rail click enters the gate without walk mode.
    // Programmatic navigation only selects the requested place; repeating an
    // agent request must never enroll the user in a private peer room.
    if (explicitHumanSelection && id === 'mesh' && districtId === 'mesh' && !agoraOpen) { enterMesh(); return; }
    if (agoraOpen) exitAgoraToForum();
    setWalking(false); setFollow(null); setDirecting(null); setFocusAgent(null); setPreset(null); const next = places.find(d=>d.id===id)!; setDistrictId(id); setSelected(next.agent); setTab(compact && id === 'gallery' ? 'evidence' : 'meet'); setSaved(false);
    setAgoraOpen(false); setWalkFrom(null);
  }

  const [selected, setSelected] = useState('henry');
  const [hovered, setHovered] = useState<string | null>(null);
  const [tab, setTab] = useState('meet');
  const isReader = selected === 'reader';
  // The Reader tab only exists for the Reader; a stale selection falls back to Meet.
  const activeTab = tab === 'read' && !isReader ? 'meet' : tab;
  const [lesson, setLesson] = useState(0);
  const requestedPlace = useAppNavigationRequests(s => s.worldPlace);
  useEffect(() => {
    if (!requestedPlace || !onPanel) return;
    // This contract names the compact habitat, even when returning from campus.
    if (!compact) { setCompact(true); return; }
    if (requestedPlace.placeId === 'mesh' || HABITAT_PLACES.some(place => place.id === requestedPlace.placeId)) {
      setFlying(false);
      setConversation(false);
      selectDistrict(requestedPlace.placeId, false);
    }
    consumeNavigationRequest('worldPlace', requestedPlace);
  }, [requestedPlace, onPanel, compact]);

  const [brief, setBrief] = useState('');
  const [criteria, setCriteria] = useState('');
  const [kind, setKind] = useState('Query');
  const [saved, setSaved] = useState(false);
  const [queryError, setQueryError] = useState('');
  const { goals, loaded } = useActiveGoals();
  const runtimeStates = useAgentRuntimeStates();
  const selectedState = runtimeStates.find(s=>s.id===selected);
  const profile = FORUM_AGENT_PROFILES[selected];
  const identity = ROSTER.find(a => a.id === selected)!;
  const agent = identity.isHenry && configuredName ? { ...identity, name: configuredName } : identity;
  const table = useAgoraMeeting(agoraRoom,roomSnapshot,active && agoraOpen,{
    avatar: selected, name: agent.isHenry ? configuredName || 'Your orchestrator' : agent.name,
  });
  function downloadBrief() {
    const content = `# ${kind} for ${agent.name}\n\nStatus: draft, not dispatched\nRequested specialist: ${agent.id}\n\n## Request\n${brief.trim()}\n\n## Acceptance criteria\n${criteria.trim() || 'Clarify with me before beginning.'}\n\n## Execution contract\nConfirm available tools and permissions. Return evidence, limitations, and any approval requests.\n`;
    const url = URL.createObjectURL(new Blob([content], { type: 'text/markdown' }));
    const a = document.createElement('a'); a.href = url; a.download = `forum-${agent.id}-brief.md`; a.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000); setSaved(true);
  }
  // The HUD rests when you are not using it and returns the moment you are.
  // The Agent Desk can be put away, so the world gets the whole window. The
  // choice is remembered: someone who explores with the desk closed should not
  // have to close it again on every visit. Walking opens the world up too, but
  // only as a default for a session that has not expressed a preference —
  // overriding a deliberate choice is worse than a slightly busy screen.
  // Flying is a third mode beside orbiting and walking. It is not a camera
  // trick: you board a craft, you fly it, and where you set it down is where
  // you continue on foot.
  const [unobstructed, setUnobstructed] = useState(false);
  const [flying, setFlying] = useState(false);
  // World click, collaborator dock and desk picker share one select→focus path.
  // Explicit selection exits walk/fly so HabitatNavigation can frame the agent.
  // Selection never commands movement, voice or a daemon job. Seated conversation
  // ownership is left alone (table camera still wins while conversation is true).
  const selectAndFocusAgent = useCallback((id: string, opts?: { markUnsaved?: boolean }) => {
    setSelected(id);
    setUnobstructed(false);
    setDirecting(null);
    setFollow(null);
    setPreset(null);
    setWalking(false);
    setFlying(false);
    setTab('meet');
    if (opts?.markUnsaved) setSaved(false);
    setFocusAgent(previous => nextAgentFocus(previous, id));
  }, []);
  const [railOpen, setRailOpen] = useState(() => {
    try { const saved=localStorage.getItem(FORUM_RAIL_KEY); return saved ? saved==='open' : !compact; } catch { return !compact; }
  });
  const cards = useDismissible();
  const [walkStartOverride, setWalkStartOverride] = useState<[number, number, number] | null>(null);
  const [deskOpen, setDeskOpen] = useState(() => {
    try {
      // Only an explicit saved preference opens the desk at launch. Automatic
      // inspection/brief actions stay in this mounted session and never write it.
      return localStorage.getItem(FORUM_DESK_KEY) === 'open';
    } catch {
      return false;
    }
  });
  const pendingWorldAgent = useCommandCenter(s => s.pendingWorldAgent);
  const clearPendingWorldAgent = useCommandCenter(s => s.clearPendingWorldAgent);
  useEffect(() => {
    // Settings can navigate here while this World was mounted but hidden. Wait
    // until it is visible, then use the same select/focus path as an in-world
    // click. A missing character is not a consumed navigation request.
    if (!onPanel || !pendingWorldAgent || !ROSTER.some(a => a.id === pendingWorldAgent)) return;
    if (agoraOpen) exitAgoraToForum();
    setAgoraOpen(false);
    setConversation(false);
    setDeskOpen(true);
    selectAndFocusAgent(pendingWorldAgent, { markUnsaved: true });
    clearPendingWorldAgent();
  }, [onPanel, pendingWorldAgent, selectAndFocusAgent, clearPendingWorldAgent, agoraOpen, exitAgoraToForum]);
  const toggleDesk = useCallback(() => {
    const next = !deskOpen;
    // Hand focus back before hiding the header's focused close button.
    if (!next) deskToggleRef.current?.focus({ preventScroll: true });
    try { localStorage.setItem(FORUM_DESK_KEY, next ? 'open' : 'closed'); }
    catch { /* a private window still gets the toggle, just not the memory */ }
    setDeskOpen(next);
  }, [deskOpen]);
  // A ground click must only issue a move while its controls are on screen.
  // Leaving this mode releases the picker, never an already accepted route.
  const showAgentDock = compact && !agoraOpen && !deskOpen && !walking && !conversation;
  const picking = active && showAgentDock && directing === selected;
  useEffect(() => {
    if (!picking) setDirecting(null);
  }, [picking, directing]);
  // Escape peels the most recent layer first: an open Agent desk closes before
  // the place rail collapses. Capture phase on window, so it runs ahead of the
  // rail's own focus-scoped handler and stops the same keypress there. It is
  // scoped to THIS world being the one on screen (`onPanel`) and to a keypress
  // that belongs to it: Escape typed in the Chat dock, a dialog, a menu or any
  // other screen is theirs, and a hidden World must never consume it. Walking,
  // flying, the Agora and the conversation own Escape themselves.
  useEffect(() => {
    if (!active || (!deskOpen && !picking) || walking || flying || agoraOpen || conversation) return;
    const key = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' && e.code !== 'Escape') return;
      if (e.defaultPrevented) return;
      const target = e.target instanceof Element ? e.target : null;
      const bare = !target || target === document.body || target === document.documentElement;
      if (!bare && !shellRef.current?.contains(target)) return;
      if (target?.closest('[role="dialog"], [aria-modal="true"], [role="menu"], [role="listbox"]')) return;
      if (document.querySelector('[role="dialog"][aria-modal="true"], dialog[open]')) return;
      e.preventDefault();
      e.stopPropagation();
      if (picking) setDirecting(null);
      else toggleDesk();
    };
    window.addEventListener('keydown', key, true);
    return () => window.removeEventListener('keydown', key, true);
  }, [active, deskOpen, picking, walking, flying, agoraOpen, conversation, toggleDesk]);

  // This is a temporary camera preference. It never dismisses a saved card
  // or a connection / loading alert, or changes a camera or an agent command.
  const canHide = showAgentDock && !directing;
  const clearView = canHide && unobstructed;
  useEffect(() => { if (!canHide) setUnobstructed(false); }, [canHide]);
  useEffect(() => {
    if (!active || !clearView) return;
    const restore = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.defaultPrevented) return;
      if (event.target instanceof Element && event.target !== document.body && !worldRef.current?.contains(event.target)) return;
      if (document.querySelector('[aria-modal="true"], dialog[open]')) return;
      event.preventDefault();
      setUnobstructed(false);
    };
    window.addEventListener('keydown', restore);
    return () => window.removeEventListener('keydown', restore);
  }, [active, clearView]);

  // The HUD rests when you are not driving; flying counts as driving.
  const hud = useHudPresence({ walking: walking || flying, enabled: active && !agoraOpen });
  const placeLabel = agoraOpen ? 'Mesh Agora' : walking ? 'Walking' : overview ? 'Overview'
    : waterGarden ? 'Water garden' : focusAgent ? agent.name : district.name;
  const workFeed = <section className="forum-work"><div className="eyebrow">Work in Flight</div>{!loaded ? <p>Waiting for the job feed. No activity is inferred.</p> : goals.length === 0 ? <p>No active jobs reported.</p> : goals.map(g=><div className="forum-job" key={g.id}><b>{g.title}</b><span>{g.state.replace(/_/g,' ')}</span>{onOpenGoal&&g.project_id&&<Button size="legacy" colors={colors} flashSuccess={false} onClick={()=>onOpenGoal(g.project_id!,g.id)}>Open job</Button>}</div>)}</section>;
  const capabilities = <ForumCapabilities onManageAgent={onManageAgent} onSkills={onNavigate?()=>onNavigate('skills'):undefined} onDevelop={()=>{
        setSelected('henry');setKind('Capability');setTab('task');setSaved(false);
        setBrief('Using our conversation and existing goals, identify a missing capability that would help. Build and test it with the existing tools, preserve the established permissions, and save a reusable skill with evidence of what it can do.');
        setCriteria('Demonstrate the capability on a representative task; record tests, limitations and the registered skill.');
      }}/>;
  const { phase, peerPresent, trust, peerAgent } = roomSnapshot;
  return <ForumActivity.Provider value={active}><PassportRoom.Provider value={{room:{phase,peerPresent,trust,peerAgent},openAgora:openIdentity}}><main ref={shellRef} className="forum-shell" style={style} data-narrow={narrowShell} data-habitat={compact} data-conversation={conversation} data-appearance={appearance} data-desk={deskOpen && !agoraOpen ? 'open' : 'closed'}>
    <section
      ref={worldRef}
      className="forum-world"
      aria-label="Interactive solarpunk forum"
      data-agora={agoraOpen ? panelOpen ? 'open' : 'stage' : undefined}
      data-unobstructed={clearView || undefined}
      data-hud={hud.awake ? 'awake' : 'resting'}
      onPointerMove={hud.wake}
      onPointerDown={hud.wake}
      onWheel={hud.wake}
      onKeyDown={hud.wake}
      onTouchStart={hud.wake}
    >
      {/* Explicit shadow-map type. A bare `shadows` makes r3f set
          `PCFSoftShadowMap`, which three 0.184 deprecated: it warns and
          silently downgrades to `PCFShadowMap` on every shadow render — 39
          warnings per load in job 18. Asking for `PCFShadowMap` outright is
          the same shadows the scene has actually been getting, without the
          deprecation path. */}
      {/* `forum-canvas` makes the canvas host its own stacking context (see
          forum.css). The in-world place tags are drei <Html> overlays, which
          portal into this host with z-index up to 16777271 by default; with
          no context around them they out-ranked the HUD lanes and QA saw
          "Automate" drawn over the Places rail and "Build" over the job feed. */}
      <ForumStageBoundary key={stageAttempt} onFailure={stageFailed}>{(startupStage >= 1) && <Canvas className="forum-canvas" style={{width:'var(--agora-width, 100%)'}} frameloop={onPanel && pageVisible ? 'always' : 'never'} shadows={{ type: PCFShadowMap }} dpr={[1, 1.5]} camera={{ position: [...(compact ? HABITAT_ARRIVAL.position : FORUM_VISTA.position)] as [number,number,number], fov: compact ? HABITAT_ARRIVAL.fov : FORUM_VISTA.fov, near: FORUM_CAMERA_NEAR, far: FORUM_CAMERA_FAR }} gl={{ antialias: true, toneMapping: AgXToneMapping, toneMappingExposure: FORUM_EXPOSURE }}>
        <ForumCanvasActivity active={active} />
        {/* Every scene suspension stays inside the Canvas. R3F would otherwise rethrow it
            to the route Suspense, which hides this whole view (HUD, stage status, Retry). */}
        <Suspense fallback={null}>
        {startupStage >= 2 && onPanel && pageVisible && <ForumLightingPreparation key={`${requestedAppearance}:${compact}:${light.attempt}`} appearance={requestedAppearance} compact={compact} attempt={light.attempt} onPrepared={light.prepared} onFailure={light.failed} />}
        <ForumProgramGate active={!revealed} />
        <ForumRevealReady active={sceneComplete} onReady={info => { skippedFrames.current = info?.skipped ?? 0; setRevealFrames(true); }} />
        <ForumStageReady onRestored={stageRestored} active={active && startupStage >= 4 && (!compact || habitatReady)} onReady={stageReady} onFailure={stageFailed} />
        {startupStage >= 2 && (agoraOpen ? <MeshAgora walking={walking} room={agoraRoom} meeting={table.meeting} wide={wide} /> : compact ? <HabitatLighting appearance={appearance} skyAttempt={light.attempt} /> : <ForumLighting appearance={appearance} />)}
        {/* The forum is hidden rather than unmounted while the Agora is open:
            an invisible group costs no draw calls, and keeping it mounted means
            the GLB is never fetched twice and its collision BVH — which the
            walker is still standing on out at the gate — is never rebuilt. */}
        {startupStage >= 2 && <group visible={!agoraOpen}>
          {!agoraOpen && <ForumPeerPresence room={agoraRoom} compact={compact} />}
          {!agoraOpen && <AgoraThreshold compact={compact} night={appearance==='night'} onEnter={enterMesh}/>}
          {compact && <GardenEscarpment night={appearance==='night'}/>}
          {compact ? <><HabitatScene night={appearance==='night'} onReady={habitatPrepared} onArchitecture={architecturePrepared} onPlanting={plantingPrepared} directing={picking ? selected : null} onDirected={(_,ok)=>{if(ok)setDirecting(null);}} />{startupStage >= 3 && decor.mount && <GardenAssetBoundary key={decor.attempt} onFailure={decor.reportFailure}><Suspense fallback={null}><HeroGardenDecor night={appearance==='night'} onBuilt={decor.reportBuilt} attempt={decor.urlAttempt} /></Suspense></GardenAssetBoundary>}</> : <VaultBoundary fallback={<Fallback />}><Suspense fallback={<Fallback />}><ForumAsset appearance={appearance} /></Suspense></VaultBoundary>}
          <ForumEnvironment appearance={appearance} active={onPanel && pageVisible} attempt={light.attempt} request={requestedAppearance} onApplied={light.didApply} onFailure={light.failed} />
          {compact && !agoraOpen && !conversation && !clearView && <AgentTrail id={selected} />}
          {compact && <HabitatOrrery conversation={conversation} onOverview={showOverview} />}
          {!compact && <ForumWater />}
          {!compact && <Suspense fallback={null}><ForumShips /></Suspense>}
          {startupStage >= 3 && <Suspense fallback={null}>{compact ? agents.mount && <GardenAssetBoundary key={agents.attempt} onFailure={agents.reportFailure}><HeroGardenAgents conversation={conversation} following={follow} directing={picking ? selected : null} socialActive={onPanel && pageVisible} selected={clearView ? '' : selected} hovered={clearView ? null : hovered} orchestratorName={configuredName||'Your orchestrator'} onHover={setHovered} onSelect={selectAndFocusAgent} onBuilt={agents.reportBuilt} attempt={agents.urlAttempt} /></GardenAssetBoundary> : <ForumAgents compact={compact} hoveredAgent={hovered} onHoverAgent={setHovered} onSelectAgent={id => selectAndFocusAgent(id, { markUnsaved: true })} />}</Suspense>}
        </group>}
        {active && flying
          ? <Suspense fallback={null}><ForumFlight
              onExit={() => setFlying(false)}
              onDisembark={(at) => {
                // Step out onto the deck the skiff is standing on, a little
                // ahead of the hull so you are beside the craft, not inside it.
                setWalkStartOverride([at[0], at[1], at[2] + 4]);
                setFlying(false);
                setWalking(true);
              }}
            /></Suspense>
          : walking
          ? <ForumWalk active={active} start={agoraOpen ? AGORA_WALK_START : walkStartOverride ?? walkStart} gardenGate={compact} heading={walkHeading} onExit={exitWalk} onInspect={inspectAgent} inMesh={agoraOpen} onEnterMesh={enterMesh} onExitMesh={exitAgoraToForum} onMeshPrompt={setMeshPrompt} onInteractionPrompt={setInteractionPrompt} onEvidence={compact ? ()=>{setInteractionPrompt(null);setWalking(false);setDeskOpen(true);setTab('evidence');} : undefined} />
          : !agoraOpen && (compact ? <HabitatNavigation conversation={conversation} district={district} focusAgent={focusAgent} overview={overview} waterGarden={waterGarden} overviewRevision={overviewRevision} follow={follow} /> : <ForumNavigation district={district} focusAgent={focusAgent} />)}
        {startupStage >= 4 && <ForumPostProcessing appearance={appearance} gentle={compact} />}
        </Suspense>
        <PerfSampler />
      </Canvas>}</ForumStageBoundary>
      <p className="forum-sr-only" role="status">{revealed && stageState === 'ready' && !(compact && agents.phase === 'loading') ? 'World ready.' : ''}</p>
      <ForumLoadingCover key={stageAttempt} revealed={revealed} reducedMotion={reducedMotion} />
      <ForumStageStatus state={coverState} onRetry={retryStage} />
      {/* The left edge is ONE column, not five boxes each pinned to the corner
          with its own hand-tuned offset. The place rail was added to that
          corner after the cards were, open by default and on top of them, and
          nothing about a set of absolute offsets can notice a newcomer: at
          1512x945 it hid the title card's "Living forum · Night" line and
          drew "Debating theatre" and "Harbor" over the place card and the job
          feed. In one flex column the rail takes whatever height is left
          between the title and the bottom cards, and scrolls inside that, so
          it cannot sit on any of them however tall the window is. */}
      <div className="forum-lane forum-lane-left">
      {/* First in the lane and never dismissible: an unpaired or refused tab
          otherwise reads as a quiet world (see ForumAuthNotice). */}
      <ForumAuthNotice compact={compact} />
      {sceneryNotice && stageState !== 'failed' && <div className="habitat-asset-alert" role="status">{sceneryNotice}{(kitNotice || assetHealth.timedOut > 0) && <> <Button size="legacy" colors={colors} flashSuccess={false} onClick={retryStage}>Retry World</Button></>}</div>}
      {!agoraOpen && !cards.isDismissed('brand') && (
        <header className="forum-brand">
          <DismissCard label="the world title" onDismiss={() => cards.dismiss('brand')} />
          <div>
            <div className="eyebrow">{compact ? placeLabel : 'World / Solar Forum'}</div>
            <h1 style={typeRamp.display}>The Solar Forum</h1>
            <p>Living forum · <span data-testid="forum-appearance">{light.applied ? light.applied === 'night' ? 'Night' : 'Day' : 'Preparing lighting'} / {lighting === 'system' ? 'follows system appearance' : 'World lighting override'}</span></p>
          </div>
          <FloatHenryToggle style={{ pointerEvents: 'auto', marginLeft: 'auto', flexShrink: 0 }} />
        </header>
      )}
      {!agoraOpen && <ForumPlaceRail
        places={places.map(d => ({ id: d.id, name: d.name, subtitle: d.subtitle }))}
        activeId={districtId}
        open={railOpen}
        colors={colors}
        onSelect={selectDistrict}
        onToggle={(next) => {
          setRailOpen(next);
          try { localStorage.setItem(FORUM_RAIL_KEY, next ? 'open' : 'closed'); } catch { /* private window */ }
        }}
        onHold={hud.hold}
      />}
      {agoraOpen && <div className="forum-location agora-heading">
        <span>Mesh Agora</span><p aria-live="polite">{table.meeting.caption}</p>
      </div>}
      {!agoraOpen && !cards.isDismissed('place') && <div className="forum-location"><DismissCard label="the place card" onDismiss={()=>cards.dismiss('place')} /><span>{district.name}</span><p>{district.subtitle}</p></div>}
      {!agoraOpen && !cards.isDismissed('feed') && <div className="forum-live"><DismissCard label="the job feed" onDismiss={()=>cards.dismiss('feed')} />{loaded ? `${goals.length} active jobs reported` : 'Job feed unavailable / connecting'}<small>Architecture preview · existing World agent feeds</small></div>}
      {/* In the left lane, not centred on its own: centred at bottom:22px it sat
          on the control hints, which span the same row. */}
      {!agoraOpen && cards.hiddenCount > 0 && (
        <div className="forum-restore" onPointerEnter={()=>hud.hold(true)} onPointerLeave={()=>hud.hold(false)}>
          <Button size="legacy" colors={colors} variant="ghost" flashSuccess={false} style={SCENE_BUTTON} onClick={cards.restoreAll}>
            {`Show ${cards.hiddenCount} hidden card${cards.hiddenCount === 1 ? '' : 's'}`}
          </Button>
        </div>
      )}
      {(!agoraOpen || walking) && !cards.isDismissed('hints') && <div className="forum-controls"><DismissCard label="the control hints" onDismiss={()=>cards.dismiss('hints')} />{agoraOpen ? (walking ? 'Arrow keys walk · Walk back through the ring or press Esc to return to the forum' : 'Drag to orbit · Esc or Return to the Forum') : flying ? 'Arrow keys fly · Space climb · C descend · Shift boost · land on a terrace, then E to step out · Esc overview' : walking ? 'Arrow keys walk · Shift faster · Mouse / drag to look · E inspect nearby agent / archive · Esc overview' : 'Drag to orbit · Scroll to explore · Select a place or walk from this place'}</div>}
      {showAgentDock && <HabitatAgentDock selected={selected} name={configuredName||'Your orchestrator'} directing={directing===selected} following={follow===selected}
        onSelect={selectAndFocusAgent}
        onDirect={()=>{setDirecting(v=>v===selected?null:selected);}}
        onFollow={() => {
          if (follow === selected) {
            setFollow(null);
            return;
          }
          setFollow(selected);
          setPreset(null);
          setFocusAgent(prev => nextAgentFocus(prev, selected));
        }}
        onConversation={sitWithOrchestrator} onInspect={()=>{setDeskOpen(true);setTab('meet');}} onBrief={()=>{setDeskOpen(true);setKind('Job');setTab('task');}} />}
      </div>
      {meshPrompt && walking && !agoraOpen && <div className="forum-gate-prompt" role="status">E · Enter Agora</div>}
      {!compact && !agoraOpen && <div className="forum-desk-toggle">
        <Button size="legacy"
          colors={colors}
          variant="ghost"
          flashSuccess={false}
          aria-expanded={deskOpen}
          aria-controls="forum-agent-desk"
          style={SCENE_BUTTON}
          onClick={toggleDesk}
        >
          {deskOpen ? 'Hide the desk' : 'Show the desk'}
        </Button>
      </div>}

      {agoraOpen && <div className="agora-tools" role="group" aria-label="Meeting table">
        {!walking && <Button size="regular" colors={colors} variant="ghost" aria-pressed={wide} flashSuccess={false}
          onClick={() => setWide(v => !v)}>{wide ? 'Table view' : 'Wide view'}</Button>}
        {roomSnapshot.phase === 'idle' && <Tooltip content={PREVIEW_HELP}>
          <Button size="regular" colors={colors} variant="ghost" flashSuccess={false}
            aria-pressed={table.rehearsing} aria-description={PREVIEW_HELP}
            onClick={() => { setWide(false); setRoomPanel(false); table.togglePreview(); }}>
            {table.rehearsing ? 'End preview' : 'Preview exchange'}
          </Button>
        </Tooltip>}
        <Button size="regular" colors={colors} variant="primary" aria-expanded={panelOpen} flashSuccess={false}
          onClick={() => setRoomPanel(!panelOpen)}>{panelOpen ? 'Hide room' : roomConnected ? 'Room' : 'Invite or verify'}</Button>
      </div>}
      {showRoomControls && <MeshAgoraControls room={agoraRoom} visible={active && showRoomControls}
        collapsed={!panelOpen} onCollapse={agoraOpen ? () => setRoomPanel(false) : undefined}
        preview={agoraOpen ? {host:selected, partner:table.partner, select:table.setPartner, active:table.rehearsing} : undefined}
        onTurn={table.onTurn} proof={table.proof} identityRequest={identityRequest}
        onEnterForum={enterForumWithFriend} onReturnToAgora={returnToAgora} />}
      {active && conversation && <OrchestratorConversation name={configuredName || 'Your orchestrator'} onLeave={leaveTable} />}
      {walking && <div className="forum-crosshair" aria-hidden="true">+</div>}
      {walking && interactionPrompt && !meshPrompt && !agoraOpen && <div className="forum-interaction-prompt" role="status">{interactionPrompt}</div>}
      {/* The bottom-right corner keeps the Agora return, skiff, and walk
          controls in one column so they never cover one another. */}
      {/* The floating chat pill owns this corner too; QA 2026-09-20 caught it
          covering half of "Walk the world". The lane's bottom clears whatever
          the pill currently measures (null while it is hidden). */}
      <div className={`forum-lane forum-lane-right ${compact ? 'habitat-view-tools' : agoraOpen ? 'forum-agora-tools' : ''}`} role={compact ? 'group' : undefined} aria-label={compact ? 'Explore World' : undefined} style={compact || agoraOpen ? undefined : { bottom: forumRightLaneBottom(chatLauncherSize) }}>
      {!conversation && <div className="forum-agora-return"><Button size="regular" colors={colors} variant={agoraOpen ? 'primary' : 'ghost'} flashSuccess={false} onClick={agoraOpen ? (roomConnected ? enterForumWithFriend : leaveMesh) : (roomConnected ? returnToAgora : enterMesh)}>{agoraOpen ? (roomConnected ? 'Enter the Forum' : 'Return to the Forum') : (roomConnected ? 'Return to Agora' : 'Enter Agora')}</Button></div>}
      {compact && !agoraOpen && <Button size="legacy" colors={colors} variant={overview && !walking ? 'ghostOn' : 'bare'} flashSuccess={false} aria-pressed={overview && !walking} onClick={showOverview}>Overview</Button>}
      {compact && !agoraOpen && !conversation && <Button size="regular" className="world-water-garden" colors={colors}
        variant={waterGarden && !walking ? 'ghostOn' : 'bare'} flashSuccess={false}
        aria-pressed={waterGarden && !walking} onClick={() => framePreset('water')}>Water garden</Button>}
      <WorldAppearance lighting={lighting} onLighting={setLighting} compact={compact} pending={lightingPending} failed={lightingFinal}
        status={lightingFinal ? `Could not apply ${requestedAppearance} lighting. Previous lighting retained.` : lightingPending ? `Preparing ${requestedAppearance} lighting…${light.applied ? ` ${light.applied === 'day' ? 'Day' : 'Night'} is still applied.` : ''}` : `${light.applied === 'day' ? 'Day' : 'Night'} lighting applied.`}
        onRetry={() => { clearForumLightingPreparation(requestedAppearance); light.retry(); }}
        onLayout={()=>{if(agoraOpen)exitAgoraToForum();setWalking(false);setFlying(false);setAgoraOpen(false);setWalkFrom(null);setWalkStartOverride(null);setDistrictId('commons');setFollow(null);setFocusAgent(null);setPreset(null);setCompact(v=>!v);}} />
      {!compact && !agoraOpen && <div className="forum-fly"><Button size="legacy" colors={colors} variant={flying?'ghostOn':'ghost'} flashSuccess={false} style={SCENE_BUTTON} onClick={()=>{
        if (flying) { setFlying(false); return; }
        setWalking(false);
        setFlying(true);
        const canvas=worldRef.current?.querySelector('canvas');
        if(canvas){canvas.tabIndex=0;canvas.focus({preventScroll:true});}
      }}>{flying?'Leave the skiff':'Fly the skiff'}</Button></div>}
      {!agoraOpen && (!compact || !walking) && <div className="forum-play"><Button size="legacy" colors={colors} variant={compact ? (walking ? 'ghostOn' : 'bare') : (walking?'ghost':'primary')} flashSuccess={false} onClick={()=>{
        if(walking){exitWalk();return;}
        // Keep the bank as the walk origin until the walker exits or changes places.
        setFollow(null); setFlying(false); if (!waterGarden) setPreset(null); setWalking(true);
        const canvas=worldRef.current?.querySelector('canvas');
        if(canvas){canvas.tabIndex=0;canvas.focus({preventScroll:true});}
        // Native WebViews may not support pointer lock. Drag + arrow look stays
        // available, so exploration does not depend on that browser feature.
        try { const result=canvas?.requestPointerLock?.(); if(result && typeof result.catch==='function')void result.catch(()=>{}); } catch { /* drag look remains available */ }
      }}>{walking?'Return to overview':'Walk the world'}</Button></div>}
      {compact && !agoraOpen && <Button size="legacy" ref={deskToggleRef} colors={colors} variant={deskOpen ? 'ghostOn' : 'bare'} flashSuccess={false} aria-expanded={deskOpen} aria-controls="forum-agent-desk" onClick={toggleDesk}>Agent desk</Button>}
      {canHide && <Button size="regular" colors={colors} className="world-clear-view" variant="bare" flashSuccess={false}
        aria-pressed={clearView} aria-label="Unobstructed view"
        title={clearView ? 'Show controls (Esc)' : 'Hide controls'}
        onClick={() => setUnobstructed(current => !current)}>{clearView ? 'Show controls' : 'Hide controls'}</Button>}
      </div>
    </section>
    <aside className="forum-panel" id="forum-agent-desk" aria-label="Agent learning and task desk" aria-hidden={!deskOpen || agoraOpen} style={{ display: deskOpen && !agoraOpen ? 'flex' : 'none', flexDirection: 'column', padding: 0, overflow: 'hidden' }}>
      <div className="agent-desk-header" style={{ position: 'sticky', top: 0, flexShrink: 0, margin: 0, padding: space.xxxl, background: colors.surface, borderBottom: `1px solid ${colors.border}` }}><h2>Agent desk</h2><Button size="legacy" colors={colors} variant="ghost" flashSuccess={false} aria-label="Close agent desk" onClick={toggleDesk}>Close</Button></div>
      <div className="agent-desk-body" style={{ flex: 1, minHeight: 0, overflowY: 'auto', padding: space.xxxl }}>
      {!compact && <><div className="eyebrow">Agent Desk</div><h2 style={typeRamp.title}>Meet your collaborators.</h2><p className="intro">{district.description}</p></>}
      {onNavigate && district.tool && district.id !== 'commons' && <Button size="legacy" colors={colors} variant="ghost" onClick={()=>onNavigate(district.tool!)} flashSuccess={false}>Open {district.name} ↗</Button>}
      {district.id === 'mesh' && <div className="note"><b>The MESH gate</b><p>Step through the gate to meet a friend in the Agora. The portal plaque shows your inference pool separately.</p><Button size="regular" colors={colors} variant={agoraOpen?'ghost':'primary'} flashSuccess={false} onClick={agoraOpen?exitAgoraToForum:enterMesh}>{agoraOpen ? 'Return to the Forum' : 'Enter the MESH ↗'}</Button></div>}
      {!compact && <div className="note"><b>{configuredName || 'Your agent'}</b><p>Your sovereign orchestrator · leads your team</p><Button size="legacy" colors={colors} flashSuccess={false} onClick={()=>{
        setWalking(false); selectAndFocusAgent('henry', { markUnsaved: true });
      }}>Find {configuredName || 'your orchestrator'}</Button></div>}
      <label className={compact ? "agent-desk-chooser-label" : "field-label"} htmlFor="forum-agent">{compact ? "Collaborator" : "Choose an agent"}</label>
      <select id="forum-agent" aria-label="Choose an agent" value={selected} onChange={e => selectAndFocusAgent(e.target.value, { markUnsaved: true })}>{ROSTER.map(a => <option key={a.id} value={a.id}>{a.isHenry ? `${configuredName || 'Your agent'} · Sovereign orchestrator` : a.name}</option>)}</select>
      <nav className="forum-tabs" aria-label="Agent desk">{(compact ? ['meet','learn','evidence','task','conversation'] : ['meet','learn','task','conversation']).flatMap(t => isReader && t==='meet' ? ['meet','read'] : [t]).map(t => <Button size="legacy" colors={colors} flashSuccess={false} key={t} aria-pressed={activeTab===t} onClick={() => setTab(t)}>{t==='meet' ? 'Meet' : t==='read' ? 'Read' : t==='learn' ? 'Learn' : t==='evidence' ? 'Evidence' : t==='task' ? (compact ? 'Brief' : 'Give a brief') : (compact ? 'Chat' : 'Conversation')}</Button>)}</nav>
      {activeTab==='meet' && (compact ? <AgentDeskProfile key={selected} id={agent.id} name={agent.name} role={profile.archetype}
        signature={profile.signature} color={agent.trimColor} status={selectedState?.hudState}
        description={profiles[selected] ?? `${agent.name} is part of the existing World roster. Its dedicated panel in the main World describes its capabilities and operating limits.`}
        manner={profile.manner} voice={profile.voice} question={profile.question} wire={agent.wire} sovereign={!!agent.isHenry}
        onChat={()=>{setTab('conversation');useCommandCenter.getState().openChatDock();}}
        onSit={sitWithOrchestrator} onBrief={()=>{setKind('Job');setTab('task');setSaved(false);}}
        onQuestion={()=>{setBrief(profile.question);setKind('Query');setTab('task');setSaved(false);}}
        onLearn={()=>setTab('learn')}
        noJob={isReader}
        roleAction={isReader ? { eyebrow: 'Start by reading something', text: 'Choose or drop a document or screenshot. The Reader saves its text to your Brain, then you can ask about it.', label: 'Read a document', onClick: () => setTab('read') } : undefined} /> : <section>{compact && agent.isHenry && <Button size="legacy" colors={colors} variant="primary" flashSuccess={false} onClick={sitWithOrchestrator}>Sit with {configuredName || 'Your orchestrator'} ↗</Button>}<div className="forum-agent-portrait" style={{borderColor:agent.trimColor}}><HeroAgentPortrait id={agent.id} size="desk" label={profile.signature} /><div><span className="eyebrow">{profile.archetype}</span><h3>{agent.name}</h3></div></div>{deskOpen && agent.isHenry && <div className="forum-passport-detail"><ForumPassport /></div>}<p role="status">Reported status: {selectedState ? selectedState.hudState : 'not yet available'}</p><p>{profiles[selected] ?? `${agent.name} is part of the existing World roster. Its dedicated panel in the main World describes its capabilities and operating limits.`}</p><div className="forum-character"><b>Working style</b><p>{profile.manner}</p><p className="forum-voice">“{profile.voice}”</p>{isReader ? <Button colors={colors} flashSuccess={false} onClick={()=>setTab('read')}>Read a document ↗</Button> : <Button size="legacy" colors={colors} flashSuccess={false} onClick={()=>{setBrief(profile.question);setKind('Query');setTab('task');setSaved(false);}}>Try a question for this role ↗</Button>}</div><div className="note"><b>What does its presence mean?</b><p>{agent.wire==='daemon' ? 'This agent has a daemon event source. Its presence alone does not confirm a connection or a running job.' : agent.wire==='sim' ? 'Ambient presence. Idle movement is simulated; it is not evidence of a running job.' : 'Static presence. This character has no live activity emitter.'}</p></div><Button size="legacy" colors={colors} flashSuccess={false} variant="primary" className="forum-primary" onClick={() => setTab('learn')}>How agents work ↗</Button></section>)}
      {activeTab==='read' && isReader && <ReaderDeskPanel agentName={agent.name} voice={profile.voice} onAsked={()=>setTab('conversation')} onOpenChat={()=>useCommandCenter.getState().openChatDock()} />}
      {activeTab==='evidence' && <HabitatLearning />}
      {activeTab==='learn' && <section><div className="lesson-count">FIELD GUIDE / 0{lesson+1}</div><h3>{lessons[lesson][0]}</h3><p>{lessons[lesson][1]}</p><div className="lesson-steps">{lessons.map((l,i) => <Button size="legacy" colors={colors} flashSuccess={false} key={l[0]} aria-label={l[0]} aria-pressed={lesson===i} onClick={() => setLesson(i)}>{i+1}</Button>)}</div><div className="note"><b>Try asking {agent.isHenry ? agent.name : (configuredName || 'your orchestrator')}</b><p>{lessons[lesson][2]}</p>{!agent.isHenry && <p>These are general questions for your orchestrator, not for {agent.name}.</p>}</div><Button size="legacy" colors={colors} flashSuccess={false} variant="primary" className="forum-primary" onClick={() => { setBrief(lessons[lesson][2]); setKind('Query'); setSaved(false); setTab('task'); }}>Use this question ↗</Button></section>}
      {activeTab==='task' && <section><h3>A clear brief is a good beginning.</h3><p>{isReader ? 'Write a question or capability request for your orchestrator, with The Reader as context.' : `Write a question, job or capability request for your orchestrator, with ${agent.name} as context.`} Execution and approvals use the existing runtime; exporting alone does not dispatch work.</p><label className="field-label" htmlFor="forum-kind">Type</label><select id="forum-kind" value={isReader && kind==='Job' ? 'Query' : kind} onChange={e => { setKind(e.target.value); setSaved(false); }}><option>Query</option>{!isReader && <option>Job</option>}<option>Capability</option></select><label className="field-label" htmlFor="forum-brief">What would you like to achieve?</label><textarea id="forum-brief" value={brief} placeholder="Describe the outcome and context…" onChange={e => { setBrief(e.target.value); setSaved(false); }} /><label className="field-label" htmlFor="forum-criteria">What would count as done?</label><textarea id="forum-criteria" className="short" value={criteria} placeholder="An artifact, a cited answer, a passing check…" onChange={e => { setCriteria(e.target.value); setSaved(false); }} /><Button size="legacy" colors={colors} flashSuccess={false} variant="primary" className="forum-primary" disabled={!brief.trim()} onClick={async()=>{
        setQueryError('');
        try { await askFromForum(brief, configuredName && agent.isHenry ? configuredName : agent.name, criteria, profile.voice, kind==='Job'&&!isReader?'job':kind==='Capability'?'capability':'query'); setTab('conversation'); }
        catch (error) { setQueryError(error instanceof Error ? error.message : 'Could not send your question.'); return false; }
      }}>{kind==='Query'||(isReader&&kind==='Job')?'Ask':kind==='Job'?'Ask to run job ·':'Develop capability with'} {configuredName || 'your orchestrator'}</Button>
      <p className="note-line">The first question or job from this desk starts a new conversation; follow-ups continue it. A capability request continues your current chat.</p>
      {queryError && <p role="alert">{queryError}</p>}
      <Button size="legacy" colors={colors} flashSuccess={false} variant="ghost" className="forum-primary" disabled={!brief.trim()} onClick={downloadBrief}>Export brief ↓</Button><p role="status" className="save-state">{saved ? 'Brief exported. No job was dispatched.' : 'Export keeps this as a draft. Send requests work through your orchestrator.'}</p></section>}
      {activeTab==='conversation' && <ForumConversation />}
      {compact ? <div className="agent-desk-support">
        <details className="agent-desk-disclosure"><summary>Work in flight <span>{loaded ? `${goals.length} active` : 'Feed pending'}</span></summary>{workFeed}</details>
        <details className="agent-desk-disclosure"><summary>Tools & skills</summary>{capabilities}</details>
        <details className="habitat-world-settings"><summary>World details & attribution</summary><p className="note">Milky Way backdrop: ESA/Gaia/DPAC; CC BY-SA 3.0 IGO; acknowledgement A. Moitinho. <a href="https://www.esa.int/ESA_Multimedia/Images/2020/12/The_colour_of_the_sky_from_Gaia_s_Early_Data_Release_32" target="_blank" rel="noreferrer">Source</a> · <a href="https://creativecommons.org/licenses/by-sa/3.0/igo/" target="_blank" rel="noreferrer">License</a>. Artistic orientation and exposure; not epoch-calibrated. Procedural planets remain illustrative.</p></details>
      </div> : <>{workFeed}{capabilities}</>}
      <footer>{compact ? placeLabel : 'World / Solar Forum'} <span>{compact ? 'The Solar Forum' : 'Architecture study'}</span></footer>
      </div>
    </aside>
  </main></PassportRoom.Provider></ForumActivity.Provider>;
}
