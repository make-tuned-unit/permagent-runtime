import { create } from 'zustand';
import { readWithDeadline } from './readWithDeadline';
import { chatModelSupportsVision, prepareImageForVision, IMAGE_UNTRUSTED_NOTE } from './imageIngest';
import { INITIAL_PRESENCE, presenceReducer, type PresenceEvent, type PresenceState } from './voicePresence';
import { forgetVoiceSession, resolveCurrentChatSession, setCachedCurrentChatSession } from './voiceHomeSession';
import { api, apiFetch, extractSystemNotice, extractText, extractThinking, hasToolActivity, readerIngest } from './api';
import { getDaemonTokenError, onDaemonTokenError } from './daemonAuth';
import { emitActivity, type ActivityEventName, type ActivitySourceSurface } from './emitActivity';
import { selectDisplayChat, thinkingShownKey } from './chatHoldCore';
import type { SessionSummary, SendOptions, MessageOrigin, DaemonMessage, SSEEvent, AppContextPayload, TokenState, HarnessRunView, SystemNotice, ResolvedModelRoute } from './api';
import { costFromFrame, parseBudgetProjection, type CodingSpend } from './costMeter';
import { maybeSpeakReply, replyDedupeKey } from './speakReplies';
import { readLiveConversation } from './voiceHandoff';
import { appendTraceRecord, sessionFrameToRecord } from './traceEvents';
import { createHiddenStream } from './hiddenStream';
import { startEventPruning } from './eventBus';
import { runViewTransition } from './viewTransition';
import { mergeModelLists } from '../components/settings/modelCatalog';
import type { Person, PersonAssociation } from '../components/projects/types';
import type { BrainMemoryTarget } from '../components/brain/brainMemoryFocus';

let sessionsLoadGeneration = 0;
let skillsLoadGeneration = 0;
let proposalsLoadGeneration = 0;
let _chatRouteWriteEpoch = 0;
let _chatRouteWriteTail: Promise<boolean> = Promise.resolve(true);
let _chatRoutePendingCount = 0;
let _chatRouteConfirmed: ResolvedModelRoute | null = null;
let _chatRouteLastRefusedEpoch = 0;
let _activeWorkspaceSaveGeneration = 0;
let _activeWorkspaceSaveTail: Promise<void> = Promise.resolve();

function enqueueActiveWorkspaceSave(workspaceId: string) {
  const generation = ++_activeWorkspaceSaveGeneration;
  const request = _activeWorkspaceSaveTail
    .catch(() => undefined)
    .then(() => api.setActiveWorkspace(workspaceId));
  _activeWorkspaceSaveTail = request.then(() => undefined, () => undefined);
  return { generation, request };
}

function waitForPendingChatRoute(): Promise<boolean> {
  if (_chatRoutePendingCount === 0) return Promise.resolve(true);
  const tail = _chatRouteWriteTail;
  return tail.then(result => {
    if (!result) return false;
    return _chatRoutePendingCount === 0 ? true : waitForPendingChatRoute();
  });
}
let _sendMessageInFlight: symbol | null = null;

// --- Types ---

export interface EventRecord {
  id: string;
  timestamp: string;
  source: string;
  event_type: string;
  severity: string;
  run_id: string | null;
  task_id: string | null;
  agent_id: string | null;
  correlation_id: string | null;
  payload: Record<string, unknown>;
}

/** Returned when ChatInput must keep the submitted draft available for retry. */
export interface SendMessageResult { restoreDraft: true; sessionId?: string | null }

export interface ToolCall {
  /** Tool-request block id, used to join the tool's response back to its call. */
  id?: string;
  name: string;
  arguments: Record<string, unknown>;
  result?: string;
  success?: boolean;
  /** Images the tool returned for the user (MCP `image` parts). */
  images?: ToolResultImage[];
  /** Set only on a call that arrived on the live stream of the turn now in
   *  flight. A call loaded from history never has it, so it can never read as
   *  "running" however many later turns stream. */
  live?: boolean;
  /** The agent has asked the owner to approve this call and it has not been
   *  answered: it is parked, not running. */
  awaitingApproval?: boolean;
  /** What the approval gate said about the parked call: the reason it asks
   *  (`prompt`) as the daemon wrote it. Display text, untrusted. */
  approvalPrompt?: string;
  /** The owner answered Approve for this parked call. The turn is no longer
   *  waiting on them; the call has not finished yet (a desktop action may still
   *  be waiting for its target app to come back to the front). */
  approvalAnswered?: boolean;
}

/** One image from a tool result. Either the bytes (`data`, base64) or, when
 *  the daemon also saved it as a session attachment, a reference the card
 *  fetches through the authed attachment route — so a multi-megabyte base64
 *  string is not held in the store next to the file it duplicates. */
export interface ToolResultImage {
  mimeType: string;
  data?: string;
  attachment?: { sessionId: string; attachmentId: string };
  /** Inline bytes over MAX_INLINE_TOOL_IMAGE_CHARS, dropped on purpose. */
  tooLarge?: boolean;
}

export interface ChatMessageImage {
  data: string;
  mimeType: string;
}

export interface ProbedMemoryRef {
  id: string;
  key: string;
  content_summary: string;
  relevance: number;
  wing: string | null;
}

export interface RecalledMemoryRef {
  id: string;
  signal_score: number;
  content_summary: string;
}

export interface ChatMessage {
  id: string;
  role: 'user' | 'assistant' | 'system';
  content: string;
  timestamp: string;
  task_id?: string;
  tool_calls?: ToolCall[];
  images?: ChatMessageImage[];
  /** The model's reasoning, if it thought before answering (disclosure UI). */
  thinking?: string;
  /** Something the daemon said about itself — out of credit, provider down. */
  notice?: SystemNotice;
  context_attached?: {
    probed_memories: ProbedMemoryRef[];
    recalled_memories: RecalledMemoryRef[];
  };
  /** UTF-16 offset of the final answer in a live aggregate, after its most
   *  recent tool request and the paragraph break before the next segment. */
  liveAnswerStart?: number;
  /** UTF-16 offset where the text written just before the latest tool request
   *  begins (the previous request's `liveAnswerStart`). */
  liveNoteStart?: number;
  /** Display-only, set with `holdNote`: this row stays on screen (an approval
   *  card with its note, an image, a notice) and is not folded into the strip. */
  holdVisible?: boolean;
  /** Display-only, set by lib/chatHold.ts while a turn runs and never stored:
   *  the note written before a tool call, which only the expanded steps strip
   *  shows. The row's own `content` is emptied in that projection. */
  holdNote?: string;
}

export interface SessionState {
  id: string;
  name: string;
  created_at?: string;
  updated_at?: string;
  message_count: number;
  /** Everything below feeds lib/sessionLabel.ts — the one label and the one
   *  conversation / agent run / system split every session surface uses. */
  user_set_name?: boolean;
  session_type?: string;
  working_dir?: string | null;
  schedule_id?: string | null;
  recipe_title?: string | null;
  first_user_text?: string | null;
  goal_id?: string | null;
  goal_title?: string | null;
  goal_project_id?: string | null;
  project_id?: string | null;
  project_name?: string | null;
}

export interface SkillState {
  id: string;
  name: string;
  description: string;
  trigger_type?: string;
  trigger_config?: Record<string, unknown>;
  steps?: Array<{ action: string; tool?: string; description?: string }>;
  /** The tool this skill was learned from (`toolUsed` on GET /permagent/skills). */
  toolUsed?: string | null;
  usageCount?: number;
  last_run?: string;
  status?: string;
  version?: string;
  created_at?: string;
  updated_at?: string;
}

// PermagentEvent types from Section C.3
export type PermagentEventType =
  | 'daemon_started' | 'daemon_stopped'
  | 'task_created' | 'task_started' | 'task_completed' | 'task_failed'
  | 'memory_added' | 'memory_recalled'
  | 'entity_added' | 'entity_updated'
  | 'decision_created' | 'decision_resolved'
  | 'agent_state_changed' | 'goal_state_changed'
  | 'browser_content_requested' | 'browser_navigate_requested'
  | 'skill_proposed' | 'skill_saved' | 'skill_triggered'
  | 'message_received' | 'stream_chunk'
  | 'integration_connected' | 'integration_error'
  | 'voice_confirm_requested' | 'voice_confirm_resolved' | 'current_chat_session_changed'
  | 'librarian_describe_started' | 'librarian_describe_token' | 'librarian_describe_retry' | 'librarian_describe_completed';

export type ConnectionStatus = 'connecting' | 'connected' | 'disconnected' | 'error';

// 'chat' means "no overlay — show the active workspace". The old Console
// overlay values ('sessions' | 'inbox' | 'trace' | 'governance') and the
// never-used 'events' are gone (2026-08 ruling): those pages live inside
// Settings and deep-link via pendingSettingsSection.
export type ActivePanel = 'chat' | 'skills' | 'settings' | 'history' | 'meetings' | 'terminal' | 'browser';

// ── Workspace types ──

export type ToolType = 'chat' | 'skills' | 'trace' | 'world' | 'terminal' | 'browser' | 'memory' | 'dashboard' | 'build' | 'grow' | 'finance' | 'automate' | 'projects' | 'people';

/** Queued Build-tab PTY launch (project chip, agent event, or a Grow action). */
export interface PendingTerminalLaunch {
  /** One press = one id. BuildView's consumer dedupes on it (pendingLaunch.ts)
   *  so a double-mount (StrictMode, or a remount mid-navigate) cannot open two
   *  tabs for the same press — reported 2026-08 as "Send to Claude" opening
   *  two terminal tabs. */
  id: string;
  rootPath: string;
  label: string;
  command?: string;
  supervisedSessionId?: string;
  /** Pasted after the CLI is up — a growth-action directive, not the command. */
  followUpInput?: string;
  /** When this harness session ends, report the action as implemented. */
  growthAction?: { projectId: string; actionId: string };
}

/** Producers rarely care about the launch id — the store mints one when omitted. */
export type PendingTerminalLaunchInput = Omit<PendingTerminalLaunch, 'id'> & { id?: string };

let launchSeq = 0;

/** How long a `/model` request stays on screen unconfirmed. The CLI prints the
 *  authoritative result; silence past this is not a success, so the request is
 *  dropped rather than promoted to a selection. */
const HARNESS_MODEL_REQUEST_TIMEOUT_MS = 3000;
let harnessModelTimer: ReturnType<typeof setTimeout> | null = null;

export interface LayoutSplit {
  type: 'split';
  direction: 'horizontal' | 'vertical';
  sizes: number[];
  children: LayoutNode[];
}

export interface LayoutPanel {
  type: 'panel';
  tool: ToolType;
  config: Record<string, unknown>;
}

export type LayoutNode = LayoutSplit | LayoutPanel;

export interface WorkspaceState {
  id: string;
  name: string;
  icon: string;
  sortOrder: number;
  layoutJson: LayoutNode;
  isDefault: boolean;
}

// Skill proposal from skill_proposed events
export interface SkillProposal {
  description: string;
  tool_used: string;
  argument_shape_hash: string;
  occurrence_count: number;
  source_task_ids: string[];
  source_session_ids?: string[];
  timestamp: string;
}

export interface ProviderInfo {
  name: string;
  displayName: string;
  description: string;
  defaultModel: string;
  /** Models to offer: what the provider's API reported (newest refresh first),
   *  then the built-in known list, de-duplicated. */
  knownModels: string[];
  /** Models from the provider's last successful refresh, with price status.
   *  Absent from a daemon without model discovery. */
  discoveredModels?: Array<{ id: string; contextLimit: number | null; recommended: boolean; priced: boolean }>;
  /** ISO time of that refresh, or null/absent when none has been stored. */
  discoveredAt?: string | null;
  configKeys: Array<{ name: string; required: boolean; secret: boolean; description?: string }>;
  isConfigured: boolean;
  isDefault: boolean;
  /** Registry classification: "Preferred" | "Builtin" | "Declarative" | "Custom".
   *  "Custom" marks a user-defined provider (added via the custom-provider flow),
   *  which is the only type that can be removed from the UI. */
  providerType: string;
  /** Who makes the models (`anthropic`, `openai`...). Pickers group on it so a
   *  custom entry sits under its vendor. Absent from a daemon without the field. */
  vendor?: string;
  /** The wire engine: `anthropic`, `openai`, `ollama`. */
  engine?: string;
  /** A user-defined provider (`custom_*`). */
  isCustom?: boolean;
  /** Published USD per million tokens by model id (display only). */
  modelPrices?: Record<string, {
    input: number; output: number; upperBound: boolean;
    longContext?: { input: number; output: number };
    contextThreshold?: number;
  }>;
  modelContextLimits?: Record<string, number>;
  /** Runs on this machine or the local network ("Local & private"). */
  local?: boolean;
}

interface CommandCenterStore {
  // --- Panel routing ---
  activePanel: ActivePanel;
  setActivePanel: (panel: ActivePanel) => void;

  // --- Workspace state ---
  workspaces: WorkspaceState[];
  activeWorkspaceId: string | null;
  workspacesLoaded: boolean;
  /** True when the latest workspace load failed. A failed fetch must not be
   *  rendered as a successful empty workspace list. */
  workspacesError: boolean;
  loadWorkspaces: () => Promise<void>;
  /**
   * #629 multi-client liveness: refetch the workspace LIST (layouts, names)
   * without touching this client's `activeWorkspaceId` — a remote layout edit
   * must update our arrangement, never yank which workspace we're looking at.
   * Falls back to the first workspace only if the active one disappeared.
   */
  refreshWorkspaces: () => Promise<void>;
  switchWorkspace: (workspaceId: string) => void;
  updateWorkspaceLayout: (workspaceId: string, layoutJson: LayoutNode) => void;
  /** Set when persisting workspace state (a layout resize, or which workspace
   *  is active) fails. The local UI keeps the optimistic value, so without
   *  this latch the app silently lies that the arrangement was saved (the old
   *  `.catch(() => {})`). Cleared by a later successful save of the same kind
   *  or an explicit retry. Rendered by WorkspaceSaveErrorChip (the Dashboard
   *  SaveIndicator pattern, plus a Retry path). */
  workspaceSaveFailure: { kind: 'layout' | 'active'; workspaceId: string; message: string } | null;
  /** Re-attempt the failed workspace persistence using the CURRENT state
   *  (freshest layout / currently-active workspace, not a stale snapshot). */
  retryWorkspaceSave: () => Promise<void>;
  dismissWorkspaceSaveFailure: () => void;

  // --- Connection state ---
  connectionStatus: ConnectionStatus;

  // --- Provider state ---
  providers: ProviderInfo[];
  /** True when the last loadProviders() failed — lets the UI show a retry
      state instead of an indistinguishable, permanent "Loading…". */
  providersError: boolean;
  currentModel: string | null;
  /** Daemon-resolved Chat route, including role and session overrides. Null on
      older daemons that do not expose the projection. */
  chatResolvedRoute: ResolvedModelRoute | null;
  loadProviders: (routeWriteEpoch?: number) => Promise<void>;
  /** Resolves `false` when the provider was not switched — see `deleteSkill`. */
  setDefaultProvider: (name: string, model: string) => Promise<boolean>;
  /** Point chat (desktop and phone) at this model. Writes the chat role route,
   *  the same `/config/model-route` the phone uses, and the next message uses it.
   *  Resolves `false` when the daemon refused; nothing changes then. */
  setChatRoute: (provider: string, model: string) => Promise<boolean>;

  // --- Operational state ---
  events: EventRecord[];

  // --- Agent identity ---
  agentName: string;
  setAgentName: (name: string) => void;

  // --- Chat state ---
  chatMessages: ChatMessage[];
  /** Unsent composer content survives dock unmounts in this window. */
  chatDraft: { text: string; files: File[] };
  chatDraftSessionKey: string;
  chatDraftsBySession: Record<string, { text: string; files: File[] }>;
  pendingChatDraftsBySession: Record<string, Array<{ id: string; draft: { text: string; files: File[] } }>>;
  hasPendingChatDraftSubmission: (sessionId: string | null) => boolean;
  getChatSessionSelectionEpoch: () => number;
  setChatDraft: (patch: Partial<{ text: string; files: File[] }>) => void;
  getChatDraftForSession: (sessionId: string | null) => { text: string; files: File[] };
  saveChatDraftForSession: (sessionId: string | null, draft: { text: string; files: File[] }) => void;
  activateChatDraftForSession: (sessionId: string | null) => { text: string; files: File[] };
  moveChatDraftToSession: (fromSessionId: string | null, toSessionId: string | null) => void;
  clearChatDraftForSession: (sessionId: string | null) => void;
  beginChatDraftSubmission: (sessionId: string | null, id: string, draft: { text: string; files: File[] }) => void;
  settleChatDraftSubmission: (id: string, failedDraft?: { text: string; files: File[] }) => { sessionId: string | null; draft: { text: string; files: File[] } | null } | null;
  /** Replace the selected composer text while retaining its files. */
  insertChatDraft: (text: string) => void;
  /** Main-window signal: open the dock once the detached window is gone. */
  chatReturnPending: boolean;
  chatSessionId: string | null;
  /** The suite-wide CURRENT chat session (daemon-owned; every chat surface
   *  follows it). `null` until first learned. Browsing History does not move
   *  it; sending a message in a non-current chat does. */
  currentChatSessionId: string | null;
  voiceHomeRevision: number;
  forgetDeletedVoiceSession: (id: string) => void;
  /** A current-session change the dock has not yet followed (deferred while a
   *  reply or voice turn is in flight). VoiceHost flushes it when idle. */
  pendingFollowSessionId: string | null;
  /** Mark a parked tool call as answered by the owner (Approve). */
  markApprovalAnswered: (callId: string) => void;
  /** Apply a `current_chat_session_changed` frame (or a fetched value). */
  applyCurrentChatSession: (sessionId: string) => void;
  /** Dock "new chat": create a plain chat, make it current suite-wide, show it. */
  startNewCurrentChat: () => Promise<string | null>;
  /** A saved session names both a provider and model. Restoration can still
      fail, so this is evidence to allow a retry, not proof of readiness. */
  chatSessionRouteEvidence: boolean;
  /** Non-null when the last loadSessionMessages failed transiently (daemon
   *  hiccup, network) — the #568-lesson surface: MessageList renders it inline
   *  with a Retry instead of the old silent catch that disowned the session.
   *  Null while loading and after a successful load. */
  sessionLoadError: string | null;
  /** Non-null when the client has no working daemon credential: the token read
   *  failed, or the daemon answered 401. Every request — including the `/events`
   *  stream the agent's replies ride — is then rejected, so the agent goes
   *  silent. Mirrored from `onDaemonTokenError` and rendered by MessageList:
   *  a dead agent must not look like a quiet one. */
  daemonAuthError: string | null;
  /** False while loadSessionMessages is in flight. The greeting (bubble +
   *  auto-speak) must not render off a momentarily-empty list: on pop-out the
   *  history fetch races the identity fetch and the greeting fired over an
   *  existing conversation every time. */
  chatHistoryLoaded: boolean;
  /** Bumped each time the user sends a message. The message list observes it to
   *  re-pin to the live end (a reader who scrolled up earlier has just spoken,
   *  so they want the reply), identically in the dock and the pop-out. */
  chatSendNonce: number;
  /** Honest progress line while attachments upload / are prepared; null when idle. */
  attachmentStatus: string | null;
  /** Files dropped on the app shell, awaiting the dock chat's composer. The
   *  shell drop handler queues here when the DOCK is the open chat surface —
   *  popping a whole window out over the app was the old (wrong) behavior. */
  pendingChatFiles: File[] | null;
  queueChatFiles: (files: File[]) => void;
  takeChatFiles: () => File[] | null;
  addChatMessage: (msg: ChatMessage) => void;
  _streamingMessageId: string | null;
  /** Tool activity arrived since the last delta — the next text/thinking is a
   *  NEW segment and owes the reader a paragraph break. Tracked PER CHANNEL:
   *  a thinking-only delta consuming a single flag would leave the following
   *  text glued ("…works.Let me dig deeper…"), which then SNAPPED into shape
   *  on the Finish rehydrate. */
  _textBreakPending: boolean;
  _thinkingBreakPending: boolean;
  /** request_id of the in-flight reply turn (client-generated in api.sendReply,
   *  re-adopted from the daemon's ActiveRequests SSE event on reconnect). The
   *  Stop button's cancel target; null when idle. */
  _activeRequestId: string | null;
  /** Explicit Stop intent, correlated to the session/request/placeholder that
   *  was active when the user clicked Stop. A Finish reason of `stop` also
   *  occurs on ordinary successful replies, so it is only treated as a user
   *  stop after the matching cancel POST is confirmed. */
  _explicitStopAttempt: ExplicitStopAttempt | null;
  _pendingContext: { probed_memories: ProbedMemoryRef[]; recalled_memories: RecalledMemoryRef[] } | null;

  // --- SSE streaming ---
  isStreaming: boolean;
  /**
   * Latest token + cost state from the SSE stream — updated on every Message /
   * Finish frame (each carries `token_state`). The always-on Build meter reads
   * this; it is the live, single-sourced $ with no extra endpoint.
   */
  liveTokens: TokenState | null;
  /**
   * Latest spend announcement from the CODING HARNESS's own session — arrives
   * via the daemon's `session_spend_changed` bus frame on the SAME /events
   * socket livenessSync.ts already consumes (see livenessSync.ts's
   * APPLY_BY_TYPE lane), not the chat SSE stream. This is deliberately a
   * SEPARATE slice from `liveTokens`, not a merge into it: `liveTokens` is the
   * browser CHAT session's ledger, `codingSpend` is the CLI harness's
   * (`permagent run --recipe permagent-coding --interactive`) — they have
   * always been two different sessions with two different ids, and the Build
   * meter reading `liveTokens` while the user coded (a stream that stays idle
   * the whole time) is exactly the bug this field exists to fix: the meter
   * was reading a real number off the wrong account. Collapsing the two
   * into one field would resurrect that bug the moment either session was
   * momentarily idle.
   */
  codingSpend: CodingSpend | null;
  codingSpendLastKnown: CodingSpend | null;
  codingHarnessHydration: 'initial' | 'active' | 'none' | 'unavailable';
  setCodingSpend: (spend: CodingSpend) => void;
  /** Active harness identity used to prevent chat-account substitution. Null
   * means the one-shot active-run read found no live harness. */
  codingHarnessRunId: string | null;
  codingHarnessRevision: number;
  hydrateCodingHarness: () => Promise<void>;
  /** `origin` says who wrote `text`. Only the chat composer passes 'typed'; a
   *  prompt the app builds (Grow, Echo, enrichment...) is 'composed', and so is
   *  any caller that says nothing (the safe default: it can embed CRM or RSS
   *  text, so the daemon must not count it as the owner's own instruction). */
  sendMessage: (text: string, files?: File[], opts?: SendOptions) => Promise<SendMessageResult | boolean | void>;
  /** Interrupt the in-flight turn: POST /sessions/{id}/cancel with the active
   *  request_id. Returns true when the daemon confirmed a live request was
   *  cancelled (a terminal Finish follows on SSE and settles the UI); false
   *  when there was nothing to cancel — locally idle, the request_id hasn't
   *  landed yet, or the daemon answered {cancelled:false} (stale id: the turn
   *  already ended or the daemon restarted), in which case streaming state is
   *  reconciled to idle here because no terminal frame will ever arrive.
   *  Throws if the cancel POST itself fails (agent still alive). */
  stopStreaming: () => Promise<boolean>;
  /**
   * Decision Inbox deep-link (#303): open a fresh chat session seeded with a
   * decision's context and a context-aware opening turn. Set transiently while
   * the seed turn is sent so buildAppContext can carry the id to the daemon.
   */
  discussSeedDecisionId: string | null;
  /** Resolves `false` when no conversation was started, so nothing ticks. */
  discussDecision: (decisionId: string, headline: string) => Promise<boolean>;
  /** Start a fresh chat session and make it the current one (no message is sent).
   *  Returns the new session id, or null when it could not be created or the
   *  user chose another session while it was being created. */
  startFreshChatSession: (notice: string) => Promise<string | null>;

  /**
   * What "Discuss with {agent}" just did, said out loud on the surface it
   * lands you on. The action replaces the whole chat — a real, invisible side
   * effect on a button whose label promises only a discussion.
   */
  discussNotice: { tone: 'info' | 'error'; text: string } | null;
  clearDiscussNotice: () => void;

  /**
   * Goal-detail modal (#503): the single detail view every goal surface — Kanban
   * card, Decision Inbox row, dashboard "in flight" item — opens. Set transiently
   * to a {projectId, cardId} target; a host mounted at the app root renders the
   * modal whenever it is non-null. Mirrors the discussDecision deep-link seam.
   */
  goalDetail: { projectId: string; cardId: string } | null;
  openGoalDetail: (projectId: string, cardId: string) => void;
  closeGoalDetail: () => void;
  /**
   * Person-detail modal (CRM epic slice 2): the read-only person view opened
   * from a project's People panel *or* from the global people directory.
   *
   * Carries a bare {@link Person} so the modal needs no extra fetch. The
   * project-association fields live in `association` rather than on the person,
   * because the directory has no project context — `projectId` and
   * `association` are both null there, and the modal hides the project-role and
   * disassociate affordances accordingly.
   */
  personDetail: {
    projectId: string | null;
    person: Person;
    association: PersonAssociation | null;
  } | null;
  openPersonDetail: (
    projectId: string | null,
    person: Person,
    association?: PersonAssociation | null,
  ) => void;
  /** Merge a freshly-fetched person into the open detail, if it's the same row. */
  patchPersonDetail: (person: Person) => void;
  closePersonDetail: () => void;
  /**
   * Monotonic revision the People panel and the directory re-fetch on. Bumped
   * after a local mutation, and by `livenessSync` when a `person_changed` event
   * arrives on /events (so a second client's create/associate lands here too).
   */
  peopleRev: number;
  bumpPeople: () => void;
  /**
   * #629 multi-client liveness: monotonic revision bumped when a
   * `project_changed` event arrives on /events — the projects list and the
   * per-project Documents/Memories/Notes panels refetch on it, so a write from
   * a second device pushes here instead of waiting for a poll (or forever).
   */
  projectsRev: number;
  bumpProjects: () => void;
  /**
   * The one "which project am I looking at" (J7).
   *
   * Projects, Grow and Build each tracked their own, so opening a project on
   * one surface told the other two nothing and "which project is this?" had
   * three right answers. This is the single selection they all read.
   *
   * The explicit escape hatch: **Build's terminal tabs keep their own
   * `rootPath`**, fixed at tab creation. Changing the current project must
   * never re-point a shell somebody is working in — it changes what the next
   * launch will target, not what the running one is doing.
   */
  currentProjectId: string | null;
  setCurrentProject: (id: string | null) => void;
  /**
   * Monotonic revision bumped when a `config_changed` event arrives on
   * /events. Every Settings pane reads its config on mount and never again, so
   * before this a key changed by the agent — or on another device — left the
   * pane showing a value that was no longer true, with nothing to correct it
   * short of navigating away and back. Panes add this to their load effect's
   * deps; that is the whole subscription.
   */
  configRev: number;
  bumpConfig: () => void;
  /**
   * Monotonic revision bumped when a `finance_changed` event arrives on
   * /events. The Finance view polls `/api/finance` once a minute; this makes an
   * agent's trade record or watchlist edit land immediately instead of up to
   * 60s later.
   */
  financeRev: number;
  bumpFinance: () => void;
  /**
   * #629: bumped when `identity_changed` arrives — identity consumers
   * (chat header, world nameplate, settings persona) re-read
   * /api/agent/identity. `refreshIdentity` also updates `agentName` directly.
   */
  identityRev: number;
  refreshIdentity: () => Promise<void>;
  switchToSession: (sessionId: string) => Promise<void>;
  deleteSession: (sessionId: string) => Promise<void>;
  renameSession: (sessionId: string, name: string) => Promise<boolean>;

  // --- Skills state ---
  skills: SkillState[];
  skillsLoading: boolean;
  /**
   * Why the last load failed, or null. Separate from `skills: []` on purpose:
   * the Library's empty copy ("No skills saved yet — skills are created when
   * your agent detects repeated patterns") is a good sentence and a false one
   * when the fetch never landed. Empty is a fact about the library; error is a
   * fact about the connection, and they are not the same screen.
   */
  skillsError: string | null;
  selectedSkillId: string | null;
  setSelectedSkillId: (id: string | null) => void;
  loadSkills: () => Promise<void>;
  /** Resolves `false` when the delete did not land, so the control that asked
   *  for it can say so instead of ticking. */
  deleteSkill: (id: string) => Promise<boolean>;
  updateSkill: (id: string, updates: Partial<SkillState>) => Promise<boolean>;

  // --- Skill proposals ---
  pendingSkillProposal: SkillProposal | null;
  proposals: SkillProposal[];
  /** Resolves `false` when the skill was not created — see `deleteSkill`. */
  saveSkillProposal: () => Promise<boolean>;
  dismissSkillProposal: () => Promise<void>;
  loadProposals: () => Promise<void>;
  /** Resolves `false` when the skill was not created — see `deleteSkill`. */
  saveProposal: (proposal: SkillProposal) => Promise<boolean>;
  dismissProposal: (argumentShapeHash: string) => Promise<void>;

  // --- Sessions state ---
  sessions: SessionState[];
  /** True when the last loadSessions() failed — lets SessionsList show an
      inline error + retry instead of the lying "No sessions yet" empty state
      (#568 empty-body lesson; mirrors providersError). */
  sessionsError: boolean;
  sessionsLoading: boolean;
  loadSessions: () => Promise<void>;

  // --- Event filters ---
  eventTypeFilter: string;
  setEventTypeFilter: (type: string) => void;

  // --- Actions ---
  loadEvents: (params?: { type?: string; limit?: number }) => Promise<void>;
  loadSessionMessages: (sessionId: string, opts?: {
    quiet?: boolean;
    retainMessageId?: string | null;
  }) => Promise<void>;
  handleSessionEvent: (data: SSEEvent, lastEventId?: string) => void;
  clearEvents: () => void;

  // --- Project navigation (from agent/voice) ---
  pendingProjectNavigation: string | null;
  setPendingProjectNavigation: (id: string | null) => void;

  pendingPersonNavigation: { entity_uuid?: string; person?: string } | null;
  setPendingPersonNavigation: (pending: { entity_uuid?: string; person?: string } | null) => void;

  // --- Note deep-link: "note saved" notification → the note on Details ---
  // Mirrors openCardOnBoard: pendingProjectNavigation does the (self-healing)
  // project hop; this adds only what it doesn't cover — force the Details
  // lens and expand/scroll the note row in NotesPanel.
  pendingNoteNavigation: { projectId: string; noteId: string } | null;
  /** The meeting whose page the Meetings view shows; null shows the library. */
  activeMeeting: { meetingId: string; noteId: string | null; title: string | null } | null;
  /** Open a meeting's page (the one way every surface reaches it). `title` lets the page show the real title while it loads. */
  openMeeting: (meetingId: string, noteId?: string | null, title?: string | null) => void;
  /** Back to the library (keeps the Meetings view open). */
  closeMeeting: () => void;
  focusProjectNote: (projectId: string, noteId: string) => void;
  clearPendingNoteNavigation: () => void;

  // --- Brain-loop: "View in Brain" deep-link (surface a specific memory) ---
  // Product surfaces that write into the Brain (Projects Memories panel, Notes,
  // Codebase index) close the loop by focusing the memory they created back in
  // the Brain view. focusBrainMemory stashes the target + navigates to the Brain
  // (the 'memory' tool); BrainView consumes it (graph-preferred, preview
  // fallback) and opens that memory's side panel. Reusable by any future caller
  // that has a memory id/key (e.g. the operator last-mile).
  pendingBrainMemory: BrainMemoryTarget | null;
  focusBrainMemory: (target: BrainMemoryTarget) => void;
  clearPendingBrainMemory: () => void;

  // --- Settings deep-link (from agent/voice: "Settings → <pane>") ---
  pendingSettingsSection: string | null;
  setPendingSettingsSection: (section: string | null) => void;

  // --- Settings → Agents deep-link (Automate / World → manage an agent) ---
  pendingAgentFocus: string | null;
  openAgentSettings: (id: string | null) => void;
  clearPendingAgentFocus: () => void;
  pendingWorldAgent: string | null;
  /** False when no workspace holds the World view: there is nowhere to fly to,
   *  and the caller must say so rather than leave a control that looks like it
   *  worked. */
  focusWorldAgent: (id: string) => boolean;
  clearPendingWorldAgent: () => void;

  // --- Decision Inbox deep-link (J3: Home is the canonical rendering) ---
  /** A reference elsewhere asked to be taken to Home's decisions card. */
  pendingDecisionInbox: boolean;
  /** False when no workspace holds Home: there is nowhere to send the user,
   *  and the caller must say so rather than leave a control that looks like it
   *  worked (the `focusWorldAgent` rule). */
  openDecisionInbox: () => boolean;
  clearPendingDecisionInbox: () => void;

  // --- Project terminal launch (from agent: project_launch event) ---
  pendingTerminalLaunch: PendingTerminalLaunch | null;
  setPendingTerminalLaunch: (launch: PendingTerminalLaunchInput | null) => void;

  // --- Harness model switching (the user 2026-09-18: "The model picker dropdown
  // disappeared. It would make sense for it to be on the bottom bar with the
  // costs and I could switch between models.") ---
  //
  // It had not been removed: it lived in TerminalManager's tab strip and only
  // rendered for a `permagent run --interactive` tab, so two plain shell tabs
  // made it vanish. The control belongs next to the money it spends, and the
  // money is rendered by CostStatusline — a SIBLING of the terminal under
  // BuildView, not a child. So the state moved up here rather than being
  // copied sideways: one selection, read and written by whichever surface is
  // on screen, which is what makes it impossible for two pickers to disagree.
  // It sits beside `codingSpend`/`codingHarnessRunId` because "which harness
  // is live, and what is it costing" is already a store-level concept.
  /** PTY session id of the active Permagent interactive harness — the only
   *  terminal that accepts `/model`. Null when there is nothing to switch, and
   *  the statusline says so rather than offering a control that does nothing. */
  harnessModelSessionId: string | null;
  /** Confirmed selection per harness session. Written only when the CLI has
   *  printed its own confirmation — never optimistically on the PTY write. */
  harnessModelSelections: Record<string, { provider: string; model: string }>;
  /** The in-flight switch, so the surface can say "requested x/y" without
   *  claiming it happened. Cleared on confirmation, on a failed write, or when
   *  the CLI stays silent past the timeout. */
  harnessModelRequest: { sessionId: string; provider: string; model: string } | null;
  /** TerminalManager publishes the switchable session (null when the active
   *  tab is a plain shell, or when there is no terminal at all). */
  setHarnessModelSession: (sessionId: string | null) => void;
  requestHarnessModel: (value: { provider: string; model: string }) => Promise<void>;
  /** Called with the CLI's own confirmation line as evidence. */
  confirmHarnessModel: (sessionId: string, value: { provider: string; model: string }) => void;
  /** One-shot Grow lens (Home growth card → Results). Consumed then cleared. */
  openGrowLens: 'results' | null;
  setOpenGrowLens: (lens: 'results' | null) => void;

  // --- In-app browser navigation (chat links, agent tour #353) ---
  pendingBrowserUrl: string | null;
  /** Optional daemon request awaiting the new webview becoming the active tab. */
  pendingBrowserNavigationRequestId: string | null;
  /** Shared daemon deadline for an agent-requested navigation. */
  pendingBrowserNavigationDeadlineUnixMs: number | null;
  // Grow deep-link (2026-07-11): Projects → 'Grow this project' sets this, the
  // Grow tab reads it to preselect the project. GrowView consumes-then-clears
  // via setOpenGrowForProject(null) (the pendingProjectNavigation pattern) so
  // a one-shot deep link can't re-select that project on every later Grow visit.
  openGrowForProject: string | null;
  growProject: (projectId: string) => void;
  setOpenGrowForProject: (id: string | null) => void;

  // Board deep-link: the dashboard's due-to-do list sets this, Projects reads
  // it to select the project, open the Kanban lens, and highlight the card.
  // Consumed-then-cleared via clearPendingCardNavigation() (same one-shot
  // pattern as openGrowForProject) so revisiting Projects later doesn't
  // re-open a board the user has since navigated away from.
  pendingCardNavigation: { projectId: string; cardId: string } | null;
  openCardOnBoard: (projectId: string, cardId: string) => void;
  clearPendingCardNavigation: () => void;
  openInBrowser: (url: string, requestId?: string, deadlineUnixMs?: number) => boolean;
  clearPendingBrowserUrl: (requestId?: string) => void;

  // --- Build tab pane visibility (#567-adjacent UX): hide either pane so
  // the other gets the full canvas. Persisted in-session only.
  buildTerminalHidden: boolean;
  buildBrowserHidden: boolean;
  toggleBuildTerminal: () => void;
  toggleBuildBrowser: () => void;

  // --- Browser overlay z-order ---
  overlayBlockingBrowser: number;
  pushBrowserOverlay: () => void;
  popBrowserOverlay: () => void;
  /** Hide the in-app browser and drop overlay counts. Used when navigate_app
   *  leaves Build so a leftover site cannot cover Grow / survive a reload. */
  dismissInAppBrowser: () => void;

  // --- Collapsed chat launcher corner reservation (#553) ---
  // Measured size of the collapsed ChatLauncher pill (null when absent, i.e.
  // the chat window is open). The Browser subtracts this corner from the
  // native webview bounds — CSS z-index cannot cover a native child surface.
  chatLauncherSize: { width: number; height: number; bottomInset?: number } | null;
  setChatLauncherSize: (size: { width: number; height: number; bottomInset?: number } | null) => void;

  // --- Browser pane rect, published for the sidebar tooltip (2026-09-01) ---
  //
  // The INVERSE of the 2026-08-19 "sidebar hover-label reservation" this
  // replaced. That version had `SidebarTooltip` publish its rect and had the
  // Browser subtract it from the native webview bounds on every hover — which
  // worked, but left the browser's geometry hostage to whether a tooltip
  // happened to be up, and #1068's own dormant-machinery warning was exactly
  // this shape of thing inviting a rewire of the bug it fixed.
  //
  // Now the Browser publishes ITS OWN rect (read-only for everyone else) and
  // never reacts to the sidebar at all — `update_browser_bounds` is called
  // for the same reasons it always was, and zero additional times for a
  // tooltip. `SidebarTooltip` reads this to keep its own portal out of the
  // native surface instead: DOM-owned space, chosen by ITS placement
  // function, never by moving the page (ui/.../sidebar/tooltipPlacement.ts).
  browserPaneRect: { x: number; y: number; width: number; height: number } | null;
  setBrowserPaneRect: (
    rect: { x: number; y: number; width: number; height: number } | null,
  ) => void;

  // --- Chat dock (2026-07-11): chat opens as a right sidebar first, detaches
  // to a window on demand (validated UX pattern). Mutually exclusive with the
  // detached window; the Browser reserves its strip like the launcher pill. ---
  chatDockOpen: boolean;
  openChatDock: () => void;
  closeChatDock: () => void;

  // --- Detached chat window liveness ---
  // True while the standalone `chat` WebviewWindow exists. Set by
  // createChatWindow (the single creation path — launcher, dock-detach,
  // App drop handler, navigate) and cleared by the launcher's close listener,
  // so the "Chat with Henry" pill hides no matter which path opened the window.
  chatWindowOpen: boolean;
  setChatWindowOpen: (open: boolean) => void;

  // --- Voice conversation mode (hands-free #19) ---
  // Published by VoiceHost while hands-free is active so ChatView (or the
  // App-level fallback) can render the full-window orb takeover. Analyser
  // getters are live taps on the TTS playback / mic audio graphs; `exit`
  // leaves hands-free.
  voiceConversation: {
    state: string;
    getPlaybackAnalyser: () => AnalyserNode | null;
    getMicAnalyser: () => AnalyserNode | null;
    exit: () => void;
    /** When the wake gate is armed: the phrase to say (e.g. `Say "Hey Henry"`). */
    wakeHint: string | null;
  } | null;
  setVoiceConversation: (conv: CommandCenterStore['voiceConversation']) => void;
  /** The World table supplies voice controls instead of the chat orb. */
  worldConversationActive: boolean;
  setWorldConversationActive: (active: boolean) => void;
  voicePresence: PresenceState;
  dispatchVoicePresence: (event: PresenceEvent) => void;

  // --- Voice engine (per-window singleton) ---
  // Hosted by VoiceHost at the WINDOW root, not inside ChatView: closing the
  // dock, detaching to a window, or switching views must never tear down the
  // mic/socket mid-conversation. VoiceButton and the orb are pure views over
  // this. Null until the host mounts.
  voiceEngine: {
    state: string;
    error: string | null;
    handsFree: boolean;
    activate: () => void | Promise<void>;
    deactivate: () => void;
    startRecording: () => void;
    stopRecording: () => void;
    interrupt: () => void;
    getAnalyser: () => AnalyserNode | null;
    getMicAnalyser: () => AnalyserNode | null;
    setHandsFree: (on: boolean) => void | Promise<void>;
    /** Wake-word surface (hands-free activation): preference + live status. */
    wakeWord: {
      enabled: boolean;
      notice?: string | null;
      setEnabled: (on: boolean) => void;
      active: boolean;
      phrase: string | null;
      gated: boolean;
    };
  } | null;
  setVoiceEngine: (engine: CommandCenterStore['voiceEngine']) => void;

  // --- Per-session SSE ---
  _eventSource: EventSource | null;
  _reconnectTimer: ReturnType<typeof setTimeout> | null;
  _reconnectAttempts: number;
  /** SSE cursor: the last `id:` seen on the stream. Sent back to the daemon as
   *  `?last_event_id=` on reconnect so the replay resumes instead of repeating
   *  the whole buffer (duplicate deltas/error bubbles — P1). */
  _lastEventId: string | null;
  /** Which session `_lastEventId` belongs to — sequence numbers are per-session,
   *  so a cursor must never leak across a session switch. */
  _lastEventSessionId: string | null;
  /** lib/chatHold.ts inputs. `chatActiveKnown`: this session's first
   *  `ActiveRequests` frame (the daemon's "what is running") has arrived.
   *  `_holdOutageReleased`: the stream stayed down long enough that the held
   *  text was let out; kept until the turn ends. `_holdAttachExpired`: the short
   *  wait for `ActiveRequests` ran out. `chatSessionUpdatedAt`: when the loaded
   *  session last changed (ms), to tell a just-finished chat from an old one. */
  chatActiveKnown: boolean;
  _holdOutageReleased: boolean;
  _holdAttachPending: boolean;
  /** Characters of each row already on screen when a turn was adopted or its
   *  held text was let out by a long outage; never taken back. */
  _holdShown: Record<string, number>;
  /** Re-read `GET /sessions/{id}` and end a held turn the daemon says is over. */
  checkTurnStillRunning: () => Promise<void>;
  chatSessionUpdatedAt: number | null;
  /** Async: awaits the daemon token before opening the SSE (C1/C2 auth). */
  connectSession: (sessionId: string) => Promise<void>;
  disconnectSession: () => void;
  ensureSession: (selectionEpoch?: number) => Promise<string | null>;
}

const MAX_EVENTS_BUFFER = 1000;
const RECONNECT_BASE_MS = 1000;
const RECONNECT_MAX_MS = 30000;

type ExplicitStopAttempt = {
  id: number;
  sessionId: string;
  requestId: string;
  streamMessageId: string | null;
  turnEpoch: number;
  cancelConfirmed: boolean | null;
  finishObserved: boolean;
};
let _explicitStopAttemptId = 0;

/** Guards the async gap in connectSession (awaiting the daemon token before
 *  constructing the EventSource): a newer connect/disconnect bumps the epoch,
 *  and a stale in-flight connect aborts instead of opening a duplicate SSE. */
let _sseConnectEpoch = 0;
let _codingHydrationGeneration = 0;

/** Pull a toolRequest's name/args, tolerating the daemon's tool_result_serde
 *  wrapper `{ status, value:{ name, arguments } }` as well as a flat shape.
 *  (The old code read `.name` off the wrapper, so every tool showed "unknown".) */
function readToolCallInner(toolCall: unknown): { name: string; arguments: Record<string, unknown> } {
  const tc = toolCall as
    | { name?: string; arguments?: Record<string, unknown>; value?: { name?: string; arguments?: Record<string, unknown> } }
    | undefined;
  const inner = tc && typeof tc === 'object' && 'value' in tc && tc.value ? tc.value : tc;
  return { name: inner?.name || 'unknown', arguments: inner?.arguments || {} };
}

/** `_meta` key a tool sets on an image part it ALSO saved as a session
 *  attachment (`{ session_id, attachment_id }`, see the daemon's `media`
 *  extension). The card then loads the served file instead of the base64. */
export const TOOL_IMAGE_ATTACHMENT_META = 'permagent/attachment';

/** Inline base64 above this (~12 MB of image) is not kept in the store. */
export const MAX_INLINE_TOOL_IMAGE_CHARS = 16 * 1024 * 1024;

/** Raster image types only: never a `text/html` a tool labelled an image, and
 *  not `image/svg+xml` (a document that can carry script, not a picture). */
const DISPLAYABLE_IMAGE_MIME = /^image\/(png|jpeg|gif|webp|avif|bmp)$/i;

export function isDisplayableImageMime(mime: string): boolean {
  return DISPLAYABLE_IMAGE_MIME.test(mime.trim());
}

type ToolResultView = { result: string; success: boolean; images?: ToolResultImage[] };

/** One MCP `image` part as the user should see it, or null. A part whose
 *  `annotations.audience` excludes `user` was meant for the model only. */
function readToolImage(part: unknown): ToolResultImage | null {
  const img = part as {
    type?: unknown; data?: unknown; mimeType?: unknown;
    annotations?: { audience?: unknown } | null;
    _meta?: Record<string, unknown> | null;
    meta?: Record<string, unknown> | null;
  } | null;
  if (!img || img.type !== 'image' || typeof img.mimeType !== 'string') return null;
  if (!isDisplayableImageMime(img.mimeType)) return null;
  const audience = img.annotations?.audience;
  if (Array.isArray(audience) && audience.length > 0 && !audience.includes('user')) return null;
  const ref = (img._meta ?? img.meta)?.[TOOL_IMAGE_ATTACHMENT_META] as
    { session_id?: unknown; attachment_id?: unknown } | undefined;
  if (ref && typeof ref.session_id === 'string' && ref.session_id
    && typeof ref.attachment_id === 'string' && ref.attachment_id) {
    return { mimeType: img.mimeType, attachment: { sessionId: ref.session_id, attachmentId: ref.attachment_id } };
  }
  if (typeof img.data !== 'string' || !img.data) return null;
  if (img.data.length > MAX_INLINE_TOOL_IMAGE_CHARS) return { mimeType: img.mimeType, tooLarge: true };
  return { mimeType: img.mimeType, data: img.data };
}

/** JSON for the raw-result fallback with any long base64 `data` elided, so an
 *  image-only result is not copied into `result` a second time. */
function stringifyWithoutBytes(value: unknown): string {
  return JSON.stringify(value ?? '', (key, v) =>
    key === 'data' && typeof v === 'string' && v.length > 256 ? `[${v.length} base64 chars omitted]` : v);
}

/** Turn a toolResponse's `toolResult` into a display string + status, plus any
 *  images meant for the user.
 *  Shape (tool_result_serde::call_tool_result):
 *    { status:'success', value:{ content:[{type:'text',text} | {type:'image',data,mimeType}] } | Content[] }
 *    { status:'error',   error: string } */
function readToolResult(toolResult: unknown): ToolResultView {
  const tr = toolResult as { status?: string; error?: unknown; value?: unknown } | undefined;
  if (!tr || typeof tr !== 'object') return { result: '', success: true };
  if (tr.status === 'error') {
    return { result: typeof tr.error === 'string' ? tr.error : JSON.stringify(tr.error), success: false };
  }
  const value = tr.value;
  const content = Array.isArray(value) ? value : (value as { content?: unknown } | undefined)?.content;
  if (Array.isArray(content)) {
    const text = content
      .filter((x): x is { type: string; text: string } =>
        !!x && (x as { type?: string }).type === 'text' && typeof (x as { text?: unknown }).text === 'string')
      .map(x => x.text)
      .join('\n');
    const images = content.map(readToolImage).filter((x): x is ToolResultImage => x !== null);
    // A tool that failed reports it with `isError: true` inside a success
    // envelope (CallToolResult::error); the card must not show it as a pass.
    const isError = (value as { isError?: unknown } | undefined)?.isError === true;
    return {
      result: text || stringifyWithoutBytes(value),
      success: !isError,
      ...(images.length > 0 ? { images } : {}),
    };
  }
  return { result: typeof value === 'string' ? value : stringifyWithoutBytes(value), success: true };
}

/** Index every toolResponse block in a conversation by its request id, so each
 *  toolRequest can be joined to the result it produced (they arrive in
 *  different messages). */
function indexToolResponses(messages: DaemonMessage[]): Map<string, ToolResultView> {
  const map = new Map<string, ToolResultView>();
  for (const m of messages) {
    for (const c of m.content) {
      if (c.type === 'toolResponse') {
        const tr = c as { type: string; id: string; toolResult?: unknown };
        if (tr.id) map.set(tr.id, readToolResult(tr.toolResult));
      }
    }
  }
  return map;
}

/** True for a user-role message that exists only to carry tool results back to
 *  the model. The daemon stores every toolResponse on a user-role message
 *  (that is the provider wire shape), so converting history one message per
 *  bubble turned each one into an empty "You" bubble wedged between two
 *  assistant turns. Its results are not lost: indexToolResponses joins them
 *  onto the assistant's tool_calls, which already render as tool cards. Any
 *  real user content (text, an image, an attachment) keeps the message. */
export function isToolResultCarrier(msg: DaemonMessage): boolean {
  if (msg.role !== 'user') return false;
  let carriesResult = false;
  for (const c of msg.content) {
    if (c.type === 'toolResponse') { carriesResult = true; continue; }
    if (c.type === 'text' && !String((c as { text?: unknown }).text ?? '').trim()) continue;
    return false;
  }
  return carriesResult;
}

/** A turn that ends (Finish, Error, the daemon dropping the request) leaves no call "live":
 *  a result-less call from it must never read as running in a later turn. */
function endLiveCalls(messages: ChatMessage[]): ChatMessage[] {
  return messages.map(m => (m.tool_calls?.some(c => c.live || c.awaitingApproval)
    ? { ...m, tool_calls: m.tool_calls.map(({ live: _l, awaitingApproval: _a, approvalAnswered: _b, ...c }) => c) }
    : m));
}

/** Convert a DaemonMessage to a ChatMessage for display. `responses` (built via
 *  indexToolResponses over the whole conversation) lights up each tool card
 *  with its result + success. */
function daemonMsgToChat(
  msg: DaemonMessage,
  index: number,
  sessionId: string,
  responses?: Map<string, ToolResultView>,
): ChatMessage {
  const toolCalls: ToolCall[] = [];
  const images: ChatMessageImage[] = [];
  for (const c of msg.content) {
    if (c.type === 'toolRequest') {
      const tr = c as { type: string; id: string; toolCall?: unknown };
      const { name, arguments: args } = readToolCallInner(tr.toolCall);
      const resp = tr.id ? responses?.get(tr.id) : undefined;
      toolCalls.push({
        id: tr.id, name, arguments: args, result: resp?.result, success: resp?.success,
        ...(resp?.images ? { images: resp.images } : {}),
      });
    } else if (c.type === 'image') {
      const img = c as { type: string; data: string; mimeType: string };
      if (img.data && img.mimeType) {
        images.push({ data: img.data, mimeType: img.mimeType });
      }
    }
  }

  const thinking = extractThinking(msg);
  return {
    id: msg.id || `hist-${sessionId}-${index}`,
    role: msg.role,
    content: extractText(msg),
    timestamp: new Date(msg.created * 1000).toISOString(),
    tool_calls: toolCalls.length > 0 ? toolCalls : undefined,
    images: images.length > 0 ? images : undefined,
    thinking: thinking || undefined,
    notice: extractSystemNotice(msg) ?? undefined,
  };
}

/**
 * Surfaces that emit no activity of their own — a `<tool>_opened` engagement
 * signal is emitted when the user navigates to the workspace hosting them, so
 * the onboarding coach knows they've used it. Keyed by the workspace's primary
 * tool (`brain` is the `memory` tool). Tools already instrumented by their own
 * events (build/terminal/browser/projects/etc.) are intentionally absent.
 */
const OPEN_EVENT_BY_TOOL: Partial<Record<ToolType, { event: ActivityEventName; surface: ActivitySourceSurface }>> = {
  world: { event: 'world_view_opened', surface: 'world' },
  memory: { event: 'brain_opened', surface: 'brain' },
  grow: { event: 'grow_opened', surface: 'grow' },
  finance: { event: 'finance_opened', surface: 'finance' },
};

/**
 * Where the shared project selection is remembered across launches. It is the
 * key ProjectsView already wrote, deliberately: consolidating the three
 * selections must not cost anyone their last-opened project.
 */
export const CURRENT_PROJECT_KEY = 'permagent-projects-last-opened';

function readStoredProject(): string | null {
  try { return localStorage.getItem(CURRENT_PROJECT_KEY); } catch { return null; }
}

/** Extract the primary tool type from a workspace layout tree. */
export function primaryToolType(node: LayoutNode): ToolType | null {
  if (node.type === 'panel') return node.tool;
  if (node.type === 'split' && node.children.length > 0) return primaryToolType(node.children[0]);
  return null;
}

/** Deep-search a layout tree for a panel hosting the given tool. */
export function layoutHasTool(node: LayoutNode, tool: ToolType): boolean {
  if (node.type === 'panel') return node.tool === tool;
  if (node.type === 'split') return node.children.some(c => layoutHasTool(c, tool));
  return false;
}

/**
 * Switch the main window to the workspace hosting `tool`, closing any overlay.
 * Shared by in-window callers (Settings) and the chat window's cross-window
 * app_navigate handler. Returns false if no workspace hosts the tool.
 *
 * R8 item 5 (coordinator ruling 2026-09-25): the switch itself runs inside
 * `runViewTransition`, which no-ops under Reduce Motion or on a WKWebView/
 * browser without `startViewTransition` — every other caller of this
 * function keeps working unmodified either way. This is the one place every
 * main-view switch passes through (sidebar rows, Settings, the cross-window
 * `app_navigate` handler), so wiring it here reaches all of them at once
 * rather than each call site separately.
 */
export function navigateToTool(tool: ToolType): boolean {
  const { workspaces, switchWorkspace, setActivePanel } = useCommandCenter.getState();
  const ws = workspaces.find(w => layoutHasTool(w.layoutJson, tool));
  if (!ws) return false;
  runViewTransition(() => {
    setActivePanel('chat');
    switchWorkspace(ws.id);
  });
  return true;
}

/** Build AppContextPayload from current store state. */
function buildAppContext(state: CommandCenterStore): AppContextPayload | undefined {
  const ws = state.workspaces.find(w => w.id === state.activeWorkspaceId);
  const toolType = ws ? primaryToolType(ws.layoutJson) : null;
  if (!toolType) return undefined;
  const ctx: AppContextPayload = { current_tab: toolType };
  if (state.activePanel !== 'chat') {
    ctx.active_panel = state.activePanel;
  }
  // Decision Inbox deep-link (#303): when a "Discuss with {persona}" click seeded
  // this session, ride the decision id out so the daemon loads + injects its full
  // context on the opening turn. Set only for the seed turn, then cleared.
  if (state.discussSeedDecisionId) {
    ctx.view_state = { discuss_decision_id: state.discussSeedDecisionId };
  }
  return ctx;
}

/** What the pane last painted from the hub: session id + a cheap digest of the
 *  daemon-derived messages. The live-sync poll compares against it so an
 *  unchanged conversation costs one GET and zero re-renders. */
let _lastSyncedSig = '';
// Track user-visible history reads separately from quiet live-sync polls.
// A quiet poll must never supersede a Finish load and strand chatHistoryLoaded.
/** Counts session reads as they start, so a read can tell a newer one replaced it. */
let _sessionReadSeq = 0;
/** Whether the latest session read came from a daemon that reports running turns. An older one
 *  does not, so no newer read can end an adopted turn and the fallback must. */
let _readsReportTurns = false;
let _sessionMessagesLoadEpoch = 0;
let _quietSessionMessagesLoadEpoch = 0;
let _sessionMessagesTurnEpoch = 0;
let _chatSessionSelectionEpoch = 0;
let _nonQuietSessionLoadInFlight = false;
const NEW_CHAT_DRAFT_KEY = '__new_chat__';
export const chatDraftKey = (sessionId: string | null) => sessionId ?? NEW_CHAT_DRAFT_KEY;
/** A terminal frame replayed from an EARLIER request (a null-cursor connect
 *  replays the session's buffered events after `ActiveRequests`) must not end
 *  the turn that is running now: the chat holds the running turn's text until
 *  it really ends, and a stale Finish would release it mid-turn. */
function isStaleTerminalFrame(data: SSEEvent, st: { isStreaming: boolean; _activeRequestId: string | null }): boolean {
  const id = (data as { request_id?: unknown }).request_id;
  return st.isStreaming && !!st._activeRequestId && typeof id === 'string' && id !== '' && id !== st._activeRequestId;
}
// Requests that ended in the last minute. A late ActiveRequests frame, a replay
// or a stale session read must not adopt one of them as a running turn.
const _finishedRequests = new Map<string, number>();
const FINISHED_KEEP = 20;
const FINISHED_FOR_MS = 60_000;
function noteRequestFinished(id: unknown) {
  if (typeof id !== 'string' || !id) return;
  _finishedRequests.delete(id);
  _finishedRequests.set(id, Date.now());
  while (_finishedRequests.size > FINISHED_KEEP) _finishedRequests.delete(_finishedRequests.keys().next().value!);
}
function recentlyFinished(id: string): boolean {
  const at = _finishedRequests.get(id);
  return at !== undefined && Date.now() - at < FINISHED_FOR_MS;
}
/** When the last frame (a heartbeat included) arrived on the open stream. */
let _lastFrameAt = Date.now();
export function lastSessionFrameAt(): number { return _lastFrameAt; }

/** Adopt a turn running in this session that this window did not start: hold it
 *  from this very update. Text already on screen is never taken back. */
function adoptRunningTurn(st: CommandCenterStore, requestId: string): Partial<CommandCenterStore> {
  if (st.isStreaming) return { _activeRequestId: st._activeRequestId && !recentlyFinished(st._activeRequestId) ? st._activeRequestId : requestId, chatActiveKnown: true, _holdAttachPending: false };
  const shown: Record<string, number> = {};
  for (const m of selectDisplayChat(st)) {
    if (m.role !== 'assistant' || (!m.content && !m.thinking)) continue;
    shown[m.id] = m.content.length;
    if (m.thinking) shown[thinkingShownKey(m.id)] = m.thinking.length;
  }
  return { isStreaming: true, _activeRequestId: requestId, chatActiveKnown: true, _holdAttachPending: false, _holdShown: shown };
}

/** What a session read says about a running turn. `ids` is the daemon's
 *  `active_request_ids`; undefined means an older daemon that does not say. */
function turnPatchFromSession(st: CommandCenterStore, ids: string[] | undefined): Partial<CommandCenterStore> {
  if (!Array.isArray(ids)) {
    // Fallback: wait briefly for the events stream's ActiveRequests frame.
    return st.chatActiveKnown ? {} : { _holdAttachPending: true };
  }
  const running = ids.filter(id => !recentlyFinished(id));
  if (running.length > 0) return adoptRunningTurn(st, running[0]);
  // Nothing is running. A turn this window only adopted is over; one it
  // started itself is never touched here (loadSessionMessages returned early).
  const patch: Partial<CommandCenterStore> = { chatActiveKnown: true, _holdAttachPending: false };
  if (st.isStreaming && !st._streamingMessageId && !!st._activeRequestId) {
    return { ...patch, isStreaming: false, _activeRequestId: null, _explicitStopAttempt: null };
  }
  return patch;
}

/** The owner stopped this turn. The hub drops the agent's stream and never
 *  stores the words written since its last saved message, so what the hold
 *  would now release is a fragment the owner never saw (and one read later the
 *  stored copy replaces it: the words would appear, then vanish). Cut the live
 *  row back to what was on screen: the shown prefix and the note written before
 *  the latest tool call. The reload that follows shows the stored copy. If a
 *  normal Finish merely crossed a late Stop, the answer was saved and appears
 *  one read later. */
function cutToWhatWasShown(rows: ChatMessage[], liveId: string, shown: Readonly<Record<string, number>>): ChatMessage[] {
  return rows.map(m => {
    if (m.id !== liveId || m.role !== 'assistant') return m;
    const noteEnd = (m.tool_calls?.length ?? 0) > 0 && m.liveAnswerStart !== undefined ? Math.max(0, m.liveAnswerStart - 2) : 0;
    const keep = Math.max(shown[m.id] ?? 0, noteEnd);
    return { ...m, content: m.content.slice(0, keep), thinking: undefined };
  });
}

/** End a turn this window only adopted (it has no placeholder of its own).
 *  The rows held from adoption can be minutes old, so ending the turn first
 *  would draw their notes as ordinary bubbles until the read lands. Read first:
 *  `turnPatchFromSession` ends the turn in the same update as the fresh rows
 *  (the finished id is filtered out). If the read fails or is superseded, end
 *  it here as before. */
function endAdoptedTurnAfterRead(
  get: () => CommandCenterStore,
  set: (fn: (s: CommandCenterStore) => Partial<CommandCenterStore>) => void,
  sid: string,
  requestId: string | null,
) {
  const read = get().loadSessionMessages(sid);
  const mine = _sessionReadSeq;
  void Promise.resolve(read).finally(() => {
    const s = get();
    // A newer read has replaced this one: it decides how the turn ends.
    if (_sessionReadSeq !== mine && _readsReportTurns) return;
    if (s.chatSessionId !== sid || !s.isStreaming || s._streamingMessageId || s._activeRequestId !== requestId) return;
    set(st => ({ isStreaming: false, _activeRequestId: null, _explicitStopAttempt: null, chatMessages: endLiveCalls(st.chatMessages) }));
  });
}

function syncSignature(sessionId: string, msgs: ChatMessage[]): string {
  return `${sessionId}|${msgs.length}|${msgs.map(m => `${m.role}${m.content.length}`).join(',')}`;
}

export const useCommandCenter = create<CommandCenterStore>((set, get) => ({
  // Panel routing
  activePanel: 'chat',
  setActivePanel: (panel) => set({ activePanel: panel }),

  // Agent identity
  agentName: 'Agent',
  setAgentName: (name) => set({ agentName: name }),

  // Workspaces
  workspaces: [],
  activeWorkspaceId: null,
  workspacesLoaded: false,
  workspacesError: false,

  loadWorkspaces: async () => {
    const selectionAtStart = _activeWorkspaceSaveGeneration;
    try {
      const [workspaces, active] = await Promise.all([
        api.getWorkspaces(),
        api.getActiveWorkspace(),
      ]);
      set(s => ({
        workspaces: workspaces.map(w => ({
          id: w.id,
          name: w.name,
          icon: w.icon,
          sortOrder: w.sortOrder,
          layoutJson: w.layoutJson as LayoutNode,
          isDefault: w.isDefault,
        })),
        activeWorkspaceId: selectionAtStart !== _activeWorkspaceSaveGeneration
          && workspaces.some(w => w.id === s.activeWorkspaceId)
          ? s.activeWorkspaceId
          : workspaces.find(w => w.id === active.workspaceId)?.id ?? workspaces[0]?.id ?? null,
        workspacesLoaded: true,
        workspacesError: false,
      }));
    } catch {
      // Keep any last-known list and active workspace. A transient daemon
      // failure is not evidence that the user has no workspaces; the shell
      // renders an explicit retry state when there is no list to preserve.
      set({ workspacesLoaded: true, workspacesError: true });
    }
  },

  refreshWorkspaces: async () => {
    try {
      const workspaces = await api.getWorkspaces();
      set(s => {
        const mapped = workspaces.map(w => ({
          id: w.id,
          name: w.name,
          icon: w.icon,
          sortOrder: w.sortOrder,
          layoutJson: w.layoutJson as LayoutNode,
          isDefault: w.isDefault,
        }));
        const activeStillExists = mapped.some(w => w.id === s.activeWorkspaceId);
        return {
          workspaces: mapped,
          activeWorkspaceId: activeStillExists
            ? s.activeWorkspaceId
            : (mapped.length > 0 ? mapped[0].id : null),
          workspacesError: false,
        };
      });
    } catch {
      // Transient refetch failure: keep the current (possibly stale) layouts —
      // never blank a working screen over a liveness refresh.
      set({ workspacesError: true });
    }
  },

  switchWorkspace: (workspaceId: string) => {
    // Re-selecting the already-active workspace (a re-click, or a daemon-driven
    // AppNavigate to the tab the user is on) is a no-op — in particular it must
    // not re-emit an "opened" engagement event for a view that never closed.
    if (get().activeWorkspaceId === workspaceId) return;
    set({ activeWorkspaceId: workspaceId });
    // The switch is applied optimistically (the tab must feel instant); the
    // persistence result is surfaced honestly instead of the old silent catch.
    const save = enqueueActiveWorkspaceSave(workspaceId);
    save.request
      .then(() => {
        // Older saves may finish after the user has switched again. Their
        // response cannot clear the newer selection's failure state.
        if (save.generation !== _activeWorkspaceSaveGeneration || get().activeWorkspaceId !== workspaceId) return;
        if (get().workspaceSaveFailure?.kind === 'active') set({ workspaceSaveFailure: null });
      })
      .catch((err: unknown) => {
        if (save.generation !== _activeWorkspaceSaveGeneration || get().activeWorkspaceId !== workspaceId) return;
        console.error('Failed to persist active workspace:', err);
        set({
          workspaceSaveFailure: {
            kind: 'active',
            workspaceId,
            message: err instanceof Error ? err.message : String(err),
          },
        });
      });
    // Report engagement for surfaces that emit nothing themselves. Boot sets
    // activeWorkspaceId directly (not via this action), so this only fires on a
    // real user/agent navigation, never on initial load.
    const ws = get().workspaces.find(w => w.id === workspaceId);
    const tool = ws ? primaryToolType(ws.layoutJson) : null;
    const open = tool ? OPEN_EVENT_BY_TOOL[tool] : undefined;
    if (open) emitActivity(open.event, open.surface);
  },

  updateWorkspaceLayout: (workspaceId: string, layoutJson: LayoutNode) => {
    set(s => ({
      workspaces: s.workspaces.map(w =>
        w.id === workspaceId ? { ...w, layoutJson } : w
      ),
    }));
    // Optimistic local update above; a failed save must not pass for a saved
    // layout (the old `.catch(() => {})` swallowed 5xx AND the raw fetch never
    // even rejected on one). Failure latches workspaceSaveFailure → retry chip.
    api.updateWorkspaceLayout(workspaceId, layoutJson)
      .then(() => {
        const f = get().workspaceSaveFailure;
        if (f?.kind === 'layout' && f.workspaceId === workspaceId) {
          set({ workspaceSaveFailure: null });
        }
      })
      .catch((err: unknown) => {
        console.error('Failed to persist workspace layout:', err);
        set({
          workspaceSaveFailure: {
            kind: 'layout',
            workspaceId,
            message: err instanceof Error ? err.message : String(err),
          },
        });
      });
  },

  workspaceSaveFailure: null,

  retryWorkspaceSave: async () => {
    const failure = get().workspaceSaveFailure;
    if (!failure) return;
    if (failure.kind === 'active') {
      const active = get().activeWorkspaceId;
      if (!active) return;
      const save = enqueueActiveWorkspaceSave(active);
      try {
        await save.request;
        if (save.generation === _activeWorkspaceSaveGeneration
          && get().activeWorkspaceId === active
          && get().workspaceSaveFailure === failure) {
          set({ workspaceSaveFailure: null });
        }
      } catch (err) {
        if (save.generation === _activeWorkspaceSaveGeneration
          && get().activeWorkspaceId === active
          && get().workspaceSaveFailure === failure) {
          set({ workspaceSaveFailure: {
            kind: 'active', workspaceId: active,
            message: err instanceof Error ? err.message : String(err),
          } });
        }
      }
      return;
    }
    try {
      const ws = get().workspaces.find(w => w.id === failure.workspaceId);
      if (ws) await api.updateWorkspaceLayout(failure.workspaceId, ws.layoutJson);
      if (get().workspaceSaveFailure === failure) set({ workspaceSaveFailure: null });
    } catch (err) {
      if (get().workspaceSaveFailure === failure) {
        set({ workspaceSaveFailure: {
          ...failure,
          message: err instanceof Error ? err.message : String(err),
        } });
      }
    }
  },

  dismissWorkspaceSaveFailure: () => set({ workspaceSaveFailure: null }),

  // Connection
  connectionStatus: 'disconnected',

  // Providers
  providers: [],
  providersError: false,
  currentModel: null,
  chatResolvedRoute: null,
  loadProviders: async (routeWriteEpoch?: number) => {
    const routeEpoch = _chatRouteWriteEpoch;
    const startedDuringPendingWrite = _chatRoutePendingCount > 0 && routeWriteEpoch === undefined;
    const isWriteRefresh = routeWriteEpoch !== undefined && routeWriteEpoch === routeEpoch;
    const mayAdoptRoute = () => routeEpoch === _chatRouteWriteEpoch
      && !startedDuringPendingWrite
      && (_chatRoutePendingCount === 0 || isWriteRefresh);
    try {
      const configResp = await api.getConfig();
      const cfgMap = ((configResp as Record<string, unknown>)['config'] ?? configResp) as Record<string, unknown>;
      const currentModel = cfgMap['GOOSE_MODEL'] as string | undefined;

      const raw = await api.getProviders();
      set({
        providersError: false,
        currentModel: currentModel || null,
        chatResolvedRoute: mayAdoptRoute()
          ? configResp.resolved_routes?.chat ?? null
          : get().chatResolvedRoute,
        providers: raw.map(p => ({
          name: p.name,
          displayName: p.metadata.display_name,
          description: p.metadata.description,
          defaultModel: p.metadata.default_model,
          knownModels: mergeModelLists(
            (p.discovered_models ?? []).map(m => m.id),
            p.metadata.known_models.map(m => m.name),
          ),
          discoveredModels: (p.discovered_models ?? []).map(m => ({
            id: m.id,
            contextLimit: m.context_limit ?? null,
            recommended: m.recommended ?? false,
            priced: m.priced ?? true,
          })),
          discoveredAt: p.discovered_at ?? null,
          configKeys: p.metadata.config_keys,
          isConfigured: p.is_configured,
          isDefault: p.is_default ?? false,
          providerType: p.provider_type,
          vendor: p.vendor,
          engine: p.engine,
          isCustom: p.is_custom,
          modelPrices: p.model_prices
            ? Object.fromEntries(Object.entries(p.model_prices).map(([id, v]) => [id, {
              input: v.input, output: v.output, upperBound: v.upper_bound,
              longContext: v.long_context, contextThreshold: v.context_threshold,
            }]))
            : undefined,
          modelContextLimits: p.model_context_limits,
          local: p.local,
        })),
      });
      if (mayAdoptRoute()) {
        _chatRouteConfirmed = configResp.resolved_routes?.chat ?? null;
      }
    } catch {
      set({ providers: [], providersError: true,
        ...(mayAdoptRoute() && _chatRoutePendingCount === 0 ? { chatResolvedRoute: null } : {}) });
      if (mayAdoptRoute() && _chatRoutePendingCount === 0) _chatRouteConfirmed = null;
    }
  },

  setDefaultProvider: async (name: string, model: string) => {
    try {
      await api.setProvider(name, model);
      set({ currentModel: model });
      await get().loadProviders();
      return true;
    } catch (e) {
      // A swallowed error here used to resolve like a success, so "Set as
      // default" ticked and the picker closed on a model the daemon never
      // took. The caller renders the failure.
      console.error('Failed to set default provider:', e);
      return false;
    }
  },

  setChatRoute: (provider: string, model: string) => {
    if (_chatRoutePendingCount === 0) _chatRouteConfirmed = get().chatResolvedRoute;
    _chatRoutePendingCount += 1;
    const request = ++_chatRouteWriteEpoch;
    // Serialize picker writes so a slower refusal cannot roll back a newer
    // selection. The optimistic row remains visible while this request waits.
    set({ chatResolvedRoute: { provider, model, source: 'configured', notice: null } });
    const write = _chatRouteWriteTail.then(async () => {
      try {
        await api.setModelRoute('chat', provider, model);
        _chatRouteConfirmed = { provider, model, source: 'configured', notice: null };
        if (request === _chatRouteWriteEpoch) await get().loadProviders(request);
        return true;
      } catch (e) {
        console.error('Failed to set chat route:', e);
        _chatRouteLastRefusedEpoch = request;
        if (request === _chatRouteWriteEpoch) set({ chatResolvedRoute: _chatRouteConfirmed });
        return false;
      }
    }).finally(() => { _chatRoutePendingCount = Math.max(0, _chatRoutePendingCount - 1); });
    _chatRouteWriteTail = write;
    return write;
  },

  // State
  events: [],

  // Chat
  chatMessages: [],
  chatDraft: { text: '', files: [] },
  chatDraftSessionKey: (() => {
    try { return chatDraftKey(localStorage.getItem('permagent-chat-session-id')); } catch { return NEW_CHAT_DRAFT_KEY; }
  })(),
  chatDraftsBySession: {},
  pendingChatDraftsBySession: {},
  hasPendingChatDraftSubmission: (sessionId) => Boolean(get().pendingChatDraftsBySession[chatDraftKey(sessionId)]?.length),
  getChatSessionSelectionEpoch: () => _chatSessionSelectionEpoch,
  setChatDraft: (patch) => set(s => {
    const key = chatDraftKey(s.chatSessionId);
    const base = s.chatDraftSessionKey === key
      ? s.chatDraft
      : s.chatDraftsBySession[key] ?? { text: '', files: [] };
    const chatDraft = { ...base, ...patch };
    return { chatDraft, chatDraftSessionKey: key, chatDraftsBySession: { ...s.chatDraftsBySession, [key]: chatDraft } };
  }),
  getChatDraftForSession: (sessionId) => {
    const s = get();
    const key = chatDraftKey(sessionId);
    const draft = s.chatDraftsBySession[key]
      ?? (s.chatDraftSessionKey === key ? s.chatDraft : { text: '', files: [] });
    return { text: draft.text, files: [...draft.files] };
  },
  saveChatDraftForSession: (sessionId, draft) => set(s => {
    const key = chatDraftKey(sessionId);
    const saved = { text: draft.text, files: [...draft.files] };
    return {
      chatDraftsBySession: { ...s.chatDraftsBySession, [key]: saved },
      ...(s.chatSessionId === sessionId ? { chatDraft: saved, chatDraftSessionKey: key } : {}),
    };
  }),
  activateChatDraftForSession: (sessionId) => {
    const s = get();
    const key = chatDraftKey(sessionId);
    const draft = s.chatDraftsBySession[key]
      ?? (s.chatDraftSessionKey === key ? s.chatDraft : { text: '', files: [] });
    const active = { text: draft.text, files: [...draft.files] };
    set({ chatDraft: active, chatDraftSessionKey: key });
    return active;
  },
  moveChatDraftToSession: (fromSessionId, toSessionId) => set(s => {
    const fromKey = chatDraftKey(fromSessionId);
    const toKey = chatDraftKey(toSessionId);
    const from = s.chatDraftsBySession[fromKey]
      ?? (s.chatDraftSessionKey === fromKey ? s.chatDraft : { text: '', files: [] });
    const to = s.chatDraftsBySession[toKey] ?? { text: '', files: [] };
    const text = !to.text ? from.text : !from.text || to.text === from.text ? to.text : `${from.text}\n\n${to.text}`;
    const files = [...from.files];
    for (const file of to.files) if (!files.includes(file)) files.push(file);
    const next = { ...s.chatDraftsBySession, [toKey]: { text, files } };
    if (fromKey !== toKey) delete next[fromKey];
    const pending = { ...s.pendingChatDraftsBySession };
    if (fromKey !== toKey && pending[fromKey]?.length) {
      pending[toKey] = [...(pending[toKey] ?? []), ...pending[fromKey]];
      delete pending[fromKey];
    }
    return {
      chatDraftsBySession: next,
      pendingChatDraftsBySession: pending,
      ...(s.chatSessionId === toSessionId ? { chatDraft: { text, files }, chatDraftSessionKey: toKey } : {}),
    };
  }),
  clearChatDraftForSession: (sessionId) => set(s => {
    const key = chatDraftKey(sessionId);
    const next = { ...s.chatDraftsBySession };
    delete next[key];
    return {
      chatDraftsBySession: next,
      ...(s.chatSessionId === sessionId && s.chatDraftSessionKey === key
        ? { chatDraft: { text: '', files: [] } }
        : {}),
    };
  }),
  beginChatDraftSubmission: (sessionId, id, draft) => set(s => ({
    pendingChatDraftsBySession: {
      ...s.pendingChatDraftsBySession,
      [chatDraftKey(sessionId)]: [...(s.pendingChatDraftsBySession[chatDraftKey(sessionId)] ?? []), { id, draft: { text: draft.text, files: [...draft.files] } }],
    },
  })),
  settleChatDraftSubmission: (id, failedDraft) => {
    let settled: { sessionId: string | null; draft: { text: string; files: File[] } | null } | null = null;
    set(s => {
      const ownerEntry = Object.entries(s.pendingChatDraftsBySession)
        .flatMap(([key, entries]) => entries.filter(entry => entry.id === id).map(entry => ({ key, entry })))[0];
      if (!ownerEntry) return {};
      const sessionId = ownerEntry.key === NEW_CHAT_DRAFT_KEY ? null : ownerEntry.key;
      let chatDraftsBySession = s.chatDraftsBySession;
      let chatDraft: { text: string; files: File[] } | undefined;
      if (failedDraft) {
        const current = s.chatDraftsBySession[ownerEntry.key]
          ?? (s.chatDraftSessionKey === ownerEntry.key ? s.chatDraft : { text: '', files: [] });
        const text = !current.text ? failedDraft.text
          : !failedDraft.text || current.text === failedDraft.text ? current.text
            : `${failedDraft.text}\n\n${current.text}`;
        const files = [...failedDraft.files];
        for (const file of current.files) if (!files.includes(file)) files.push(file);
        chatDraft = { text, files };
        chatDraftsBySession = { ...s.chatDraftsBySession, [ownerEntry.key]: chatDraft };
      }
      const pendingChatDraftsBySession = { ...s.pendingChatDraftsBySession };
      for (const [key, entries] of Object.entries(pendingChatDraftsBySession)) {
        const remaining = entries.filter(entry => entry.id !== id);
        if (remaining.length === entries.length) continue;
        if (remaining.length) pendingChatDraftsBySession[key] = remaining;
        else delete pendingChatDraftsBySession[key];
      }
      settled = { sessionId, draft: chatDraft ?? null };
      return {
        pendingChatDraftsBySession,
        chatDraftsBySession,
        ...(chatDraft && s.chatSessionId === sessionId ? { chatDraft, chatDraftSessionKey: ownerEntry.key } : {}),
      };
    });
    return settled;
  },
  insertChatDraft: (text) => get().setChatDraft({ text }),
  chatReturnPending: false,
  chatSessionId: (() => {
    try { return localStorage.getItem('permagent-chat-session-id'); } catch { return null; }
  })(),
  chatSessionRouteEvidence: false,
  currentChatSessionId: null,
  voiceHomeRevision: 0,
  forgetDeletedVoiceSession: id => {
    const homeDeleted = forgetVoiceSession(id);
    const s = get();
    const currentDeleted = s.currentChatSessionId === id;
    if (!homeDeleted && !currentDeleted && s.pendingFollowSessionId !== id) return;
    set({
      voiceHomeRevision: s.voiceHomeRevision + (homeDeleted || currentDeleted ? 1 : 0),
      currentChatSessionId: currentDeleted ? null : s.currentChatSessionId,
      pendingFollowSessionId: s.pendingFollowSessionId === id ? null : s.pendingFollowSessionId,
    });
  },
  pendingFollowSessionId: null,
  markApprovalAnswered: (callId) => {
    set(st => ({
      chatMessages: st.chatMessages.map(m => (m.tool_calls?.some(c => c.id === callId)
        ? { ...m, tool_calls: m.tool_calls.map(c => (c.id === callId ? { ...c, approvalAnswered: true } : c)) }
        : m)),
    }));
  },
  applyCurrentChatSession: (sessionId) => {
    set({ currentChatSessionId: sessionId });
    setCachedCurrentChatSession(sessionId);
    // The surface that made the change already shows it; everyone else follows.
    // Following is deferred (pending) while a reply is streaming; VoiceHost
    // flushes it once the reply and any voice turn have ended.
    if (get().chatSessionId !== sessionId) set({ pendingFollowSessionId: sessionId });
  },
  startNewCurrentChat: async () => {
    try {
      const created = await api.newCurrentChatSession('desktop');
      set({ currentChatSessionId: created.session_id, pendingFollowSessionId: null });
      setCachedCurrentChatSession(created.session_id);
      await get().switchToSession(created.session_id);
      return created.session_id;
    } catch {
      return null;
    }
  },
  sessionLoadError: null,
  daemonAuthError: getDaemonTokenError(),
  chatHistoryLoaded: true,
  chatSendNonce: 0,
  attachmentStatus: null,
  pendingChatFiles: null,
  queueChatFiles: (files) => set({ pendingChatFiles: files }),
  takeChatFiles: () => {
    const files = get().pendingChatFiles;
    if (files) set({ pendingChatFiles: null });
    return files;
  },
  _streamingMessageId: null,
  _textBreakPending: false,
  _thinkingBreakPending: false,
  _pendingContext: null,
  discussSeedDecisionId: null,

  goalDetail: null,
  openGoalDetail: (projectId, cardId) => set({ goalDetail: { projectId, cardId } }),
  closeGoalDetail: () => set({ goalDetail: null }),
  personDetail: null,
  openPersonDetail: (projectId, person, association = null) =>
    set({ personDetail: { projectId, person, association } }),
  patchPersonDetail: (person) =>
    set(s => {
      if (!s.personDetail || s.personDetail.person.entity_uuid !== person.entity_uuid) {
        return s;
      }
      return { personDetail: { ...s.personDetail, person } };
    }),
  closePersonDetail: () => set({ personDetail: null }),
  peopleRev: 0,
  bumpPeople: () => set(s => ({ peopleRev: s.peopleRev + 1 })),
  projectsRev: 0,
  bumpProjects: () => set(s => ({ projectsRev: s.projectsRev + 1 })),
  currentProjectId: readStoredProject(),
  setCurrentProject: (id) => {
    try {
      if (id) localStorage.setItem(CURRENT_PROJECT_KEY, id);
      else localStorage.removeItem(CURRENT_PROJECT_KEY);
    } catch { /* no storage — the selection still holds for this session */ }
    set({ currentProjectId: id });
  },
  configRev: 0,
  bumpConfig: () => set(s => ({ configRev: s.configRev + 1 })),
  financeRev: 0,
  bumpFinance: () => set(s => ({ financeRev: s.financeRev + 1 })),
  identityRev: 0,
  refreshIdentity: async () => {
    try {
      const id = await api.getIdentity();
      set(s => ({ agentName: id.first_name, identityRev: s.identityRev + 1 }));
    } catch {
      // Identity unreachable — keep the current name; consumers stay as-is.
    }
  },

  addChatMessage: (msg) => set(s => ({ chatMessages: [...s.chatMessages, msg] })),

  // Streaming
  isStreaming: false,
  liveTokens: null,
  codingSpend: null,
  codingSpendLastKnown: null,
  codingHarnessHydration: 'initial',
  codingHarnessRunId: null,
  // Monotonic local revision lets a one-shot hydration result avoid erasing a
  // live spend frame that landed while the HTTP request was in flight.
  codingHarnessRevision: 0,
  setCodingSpend: (spend) => set(s => {
    const previous = s.codingSpend;
    const previousAsOf = previous?.budget?.provenance.asOf;
    const nextAsOf = spend.budget?.provenance.asOf;
    // Provenance timestamps order retries within one durable session. They do
    // not order independent harness sessions: a new session may legitimately
    // start with an older provider timestamp.
    if (previous?.sessionId === spend.sessionId
      && previousAsOf && nextAsOf && Date.parse(nextAsOf) < Date.parse(previousAsOf)) return s;
    // A malformed canonical frame after a valid one is not permission to
    // replace the amount with an old scalar. Keep the last-known projection
    // separately and mark the visible state stale/unavailable.
    if (spend.budgetStatus === 'unavailable' && !spend.budget
      && previous?.budget && previous.sessionId === spend.sessionId) {
      return {
        codingSpend: { ...previous, budgetStatus: 'unavailable' },
        codingSpendLastKnown: previous,
        codingHarnessHydration: 'unavailable',
        codingHarnessRevision: s.codingHarnessRevision + 1,
      };
    }
    if (previous && previous.sessionId === spend.sessionId) {
      // A terminal announcement is authoritative; late non-terminal frames
      // (including replayed frames from an older daemon) cannot reopen it.
      if (previous.finalTurn && !spend.finalTurn) return s;
      // A legacy frame with no canonical projection must not erase a validated
      // projection by turning it back into scalar-only spend.
      if (previous.budget && !spend.budget) return s;
    } else if (previous?.budget && !spend.budget && spend.budgetStatus !== 'unavailable') {
      // Canonical harness state cannot be replaced by a legacy scalar frame,
      // even if an old session id is replayed after a newer run is active.
      return s;
    }
    return {
      codingSpend: spend,
      codingSpendLastKnown: spend.budget ? spend : s.codingSpendLastKnown,
      codingHarnessHydration: spend.budgetStatus === 'unavailable' ? 'unavailable' : 'active',
      // Keep the durable run id learned during hydration when a live spend
      // frame for that same session arrives; events intentionally carry only
      // the ledger session id.
      codingHarnessRunId: previous?.sessionId === spend.sessionId && s.codingHarnessRunId
        ? s.codingHarnessRunId : spend.sessionId,
      codingHarnessRevision: s.codingHarnessRevision + 1,
    };
  }),
  hydrateCodingHarness: async () => {
    const generation = ++_codingHydrationGeneration;
    const requestRevision = get().codingHarnessRevision;
    try {
      const runs = await api.getActiveHarnessRuns();
      // Never allow an older reconnect response to replace a newer request or
      // frame. Active runs are a bounded list; choose the newest valid identity.
      if (generation !== _codingHydrationGeneration || requestRevision !== get().codingHarnessRevision) return;
      const candidates = runs
        .filter((run): run is HarnessRunView => Boolean(
          run && typeof run.runId === 'string' && run.runId.trim()
            && typeof run.sessionId === 'string' && run.sessionId.trim()
            && Number.isFinite(Date.parse(run.updatedAt)),
        ))
        .sort((a, b) => Date.parse(b.updatedAt) - Date.parse(a.updatedAt));
      const run = candidates[0];
      if (!run) {
        const current = get().codingSpend;
        set({
          // A terminal announcement remains visible as terminal evidence after
          // the active-TTL endpoint naturally stops returning it. An empty
          // active list is never a zero-spend run.
          codingSpend: current?.finalTurn ? current : null,
          codingHarnessRunId: current?.finalTurn ? get().codingHarnessRunId : null,
          codingHarnessHydration: 'none',
          codingHarnessRevision: get().codingHarnessRevision + 1,
        });
        return;
      }

      const budget = parseBudgetProjection((run as unknown as { budget?: unknown }).budget);
      const finalTurn = run.status === 'succeeded' || run.status === 'failed' || run.status === 'cancelled';
      const base: CodingSpend = {
        sessionId: run.sessionId,
        turnUsd: null,
        sessionUsd: null,
        todayUsd: null,
        totalTokens: typeof run.tokens === 'number' && Number.isFinite(run.tokens) && run.tokens >= 0
          ? run.tokens : null,
        provider: typeof run.provider === 'string' ? run.provider : null,
        model: typeof run.model === 'string' ? run.model : null,
        workingDir: run.project || null,
        estimated: false,
        finalTurn,
        budgetStatus: budget ? 'available' : 'unavailable',
      };
      if (budget) {
        if (budget.rootSessionId !== run.sessionId) {
          base.budgetStatus = 'unavailable';
        } else {
          base.budget = budget;
          base.sessionUsd = budget.session.effectiveUsedUsd;
          base.estimated = budget.sessionBilling.isEstimated === true;
          base.provider = budget.sessionBilling.provider ?? base.provider;
          base.model = budget.sessionBilling.model ?? base.model;
          if (budget.provenance.completeness === 'unknown'
            || budget.session.completeness === 'unknown'
            || budget.session.band === 'unknown') {
            base.budgetStatus = 'unknown';
          }
        }
      }
      const current = get().codingSpend;
      if (base.budgetStatus === 'unavailable' && current?.budget && current.sessionId === run.sessionId) {
        set({
          codingSpend: { ...current, budgetStatus: 'unavailable' },
          codingSpendLastKnown: current,
          codingHarnessHydration: 'unavailable',
          codingHarnessRunId: run.runId,
          codingHarnessRevision: get().codingHarnessRevision + 1,
        });
        return;
      }
      set({
        codingSpend: base,
        codingSpendLastKnown: budget ? base : get().codingSpendLastKnown,
        codingHarnessHydration: base.budgetStatus === 'unavailable' ? 'unavailable' : 'active',
        codingHarnessRunId: run.runId,
        codingHarnessRevision: get().codingHarnessRevision + 1,
      });
    } catch {
      if (generation !== _codingHydrationGeneration || requestRevision !== get().codingHarnessRevision) return;
      // Initial 503 is an explicit unavailable harness state, not permission
      // to fall through to browser chat spend. A known projection remains as
      // last-known evidence and is rendered stale by the statusline.
      const current = get().codingSpend;
      const lastKnown = get().codingSpendLastKnown;
      set({
        codingHarnessHydration: 'unavailable',
        codingSpend: current
          ? { ...current, budgetStatus: 'unavailable' }
          : null,
        codingSpendLastKnown: lastKnown ?? current,
        codingHarnessRevision: get().codingHarnessRevision + 1,
      });
    }
  },
  _activeRequestId: null,
  _explicitStopAttempt: null,

  /**
   * Ensure a session exists. Creates one via POST /api/sessions if needed.
   * Returns the session ID or null on failure.
   */
  ensureSession: async (selectionEpoch?: number) => {
    let sessionId = get().chatSessionId;
    if (sessionId) return sessionId;
    const startingEpoch = selectionEpoch ?? _chatSessionSelectionEpoch;

    try {
      // Adopt the suite's current chat rather than minting an orphan; the
      // resolver itself falls back to a fresh plain chat if the daemon is old.
      sessionId = await resolveCurrentChatSession();
      // A user selection always wins over this mount-time resolver. If another
      // concurrent resolver already selected a session, reuse that same choice.
      if (startingEpoch !== _chatSessionSelectionEpoch || get().chatSessionId !== null) {
        return get().chatSessionId;
      }
      if (get().chatSessionId === null) get().moveChatDraftToSession(null, sessionId);
      set({ chatSessionId: sessionId, currentChatSessionId: sessionId, chatSessionRouteEvidence: false, pendingSkillProposal: null, attachmentStatus: null });
      try { localStorage.setItem('permagent-chat-session-id', sessionId); } catch { /* */ }
      get().connectSession(sessionId);
      return sessionId;
    } catch (err) {
      console.error('Failed to create session:', err);
      return null;
    }
  },

  /**
   * Send a message via POST /sessions/{id}/reply (fire-and-forget).
   * Events arrive on the per-session SSE channel and update chat state.
   */
  sendMessage: async (text: string, files?: File[], opts?: SendOptions) => {
    const state = get();
    const originatingSessionId = state.chatSessionId;
    const selectionEpoch = _chatSessionSelectionEpoch;
    const sendRouteEpoch = _chatRouteWriteEpoch;
    const capturedAppContext = buildAppContext(state);
    const restoreForSession = (sessionId?: string | null): SendMessageResult => ({
      restoreDraft: true,
      ...(sessionId !== originatingSessionId ? { sessionId } : {}),
    });
    const origin: MessageOrigin = opts?.origin === 'typed' ? 'typed' : 'composed';
    console.log('[send] entry — files:', files?.length ?? 0, 'text length:', text.length);
    if (state.isStreaming || _sendMessageInFlight !== null) return restoreForSession(originatingSessionId);
    const reservation = Symbol('chat-send');
    _sendMessageInFlight = reservation;
    const releaseSendSlot = () => { if (_sendMessageInFlight === reservation) _sendMessageInFlight = null; };
    try {
    if (_chatRoutePendingCount > 0 && !(await waitForPendingChatRoute())) {
      return restoreForSession(originatingSessionId);
    }
    if (_chatSessionSelectionEpoch !== selectionEpoch || get().chatSessionId !== originatingSessionId) {
      return restoreForSession(originatingSessionId);
    }
    // A history request must not overwrite this new turn while ensureSession,
    // attachment ingestion, or reply setup are still awaiting work.
    ++_sessionMessagesTurnEpoch;
    ++_quietSessionMessagesLoadEpoch;
    _nonQuietSessionLoadInFlight = false;
    // A Stop response from the previous completed turn must not affect this
    // new turn if its POST reply arrives late.
    set({ _explicitStopAttempt: null });

    let sessionId: string | null;
    try {
      sessionId = await get().ensureSession(selectionEpoch);
    } catch (err) {
      releaseSendSlot();
      throw err;
    }
    if (_chatSessionSelectionEpoch !== selectionEpoch
      || (originatingSessionId !== null && get().chatSessionId !== originatingSessionId)
      || (originatingSessionId === null && get().chatSessionId !== sessionId)) {
      return restoreForSession(originatingSessionId);
    }
    // Sending is what commits to a conversation: opening an old chat from
    // History leaves the suite's current chat alone, but the first message
    // sent in a non-current chat makes it current (phone, voice and watch
    // then continue THIS thread). The daemon refuses coding/recipe sessions
    // (422); that is fine, they just never become current.
    if (sessionId && get().currentChatSessionId !== sessionId) {
      set({ currentChatSessionId: sessionId });
      void Promise.resolve().then(() => api.setCurrentChatSession(sessionId, 'desktop')).catch(() => {
        if (_chatSessionSelectionEpoch === selectionEpoch) {
          set(s => (s.currentChatSessionId === sessionId ? { currentChatSessionId: null } : s));
        }
      });
    }
    if (!sessionId) {
      set(s => ({
        chatMessages: [...s.chatMessages, {
          id: `msg-${Date.now()}-err`,
          role: 'system' as const,
          content: 'Failed to create session',
          timestamp: new Date().toISOString(),
        }],
      }));
      releaseSendSlot();
      return restoreForSession(sessionId);
    }

    // Route EVERY dropped file through the local Reader (#296) BEFORE it enters
    // the message. The Reader extracts text locally (Vision OCR for images, PDF
    // text layer / UTF-8 for documents) and ingests it into the Brain. Images
    // fold the full OCR into the outgoing text so Henry can read the screenshot.
    // Only "visual" images (little/no text, e.g. a photo) also send pixels so
    // the agent can still SEE them. Documents previously died silently on drop.
    let images: Array<{ data: string; mime_type: string }> | undefined;
    let expectedChatRoute: { provider: string; model: string } | undefined;
    const digests: Array<{ name: string; summary: string; recall_query: string; ocr: boolean }> = [];
    // Keep a durable server-side identity for every dropped file. References
    // remain visible in text, while attachment_ids binds them atomically to
    // the persisted request/message for later turns and OCR retries.
    const attachmentRefs: Array<{ id: string; filename: string }> = [];
    const attachmentWarnings: string[] = [];
    const selectionIsCurrent = () => _chatSessionSelectionEpoch === selectionEpoch
      && get().chatSessionId === sessionId;
    const setAttachmentStatus = (attachmentStatus: string | null) => {
      if (selectionIsCurrent()) set({ attachmentStatus });
    };
    const retainDraft = (): SendMessageResult => {
      setAttachmentStatus(null);
      return restoreForSession(sessionId);
    };
    const retainDraftWithError = (content: string): SendMessageResult => {
      releaseSendSlot();
      if (selectionIsCurrent()) set(s => ({ attachmentStatus: null, chatMessages: [...s.chatMessages, {
        id: `msg-${Date.now()}-err`, role: 'system' as const, content, timestamp: new Date().toISOString(),
      }] }));
      return restoreForSession(sessionId);
    };
    if (files && files.length > 0) {
      const imageFiles = files.filter(f => f.type.startsWith('image/'));
      let selectedRoute: ResolvedModelRoute | null = null;
      let modelName: string | null = null;
      const routeKey = (route: ResolvedModelRoute | null, model: string | null) => route
        ? `route:${route.provider}\u0000${route.model}`
        : `model:${model ?? ''}`;
      const refreshChatRoute = async () => {
        const routeEpoch = _chatRouteWriteEpoch;
        const freshRoute = await api.getSessionChatRoute(sessionId);
        const freshModel = freshRoute.model;
        // A session read can complete after a newer picker write. Keep its
        // result for this send's validation, but do not roll the picker back.
        if (routeEpoch === _chatRouteWriteEpoch && _chatRoutePendingCount === 0
          && selectionEpoch === _chatSessionSelectionEpoch && get().chatSessionId === sessionId) {
          set({ currentModel: freshModel, chatResolvedRoute: freshRoute });
        }
        return { route: freshRoute, model: freshRoute?.model ?? freshModel };
      };

      // Resolve the actual server route at send time. The route can change
      // between provider-picker state and this send (or while files upload).
      if (imageFiles.length > 0) {
        setAttachmentStatus('Checking image support…');
        try {
          const fresh = await refreshChatRoute();
          selectedRoute = fresh.route;
          modelName = fresh.model;
          if (selectedRoute) expectedChatRoute = { provider: selectedRoute.provider, model: selectedRoute.model };
        } catch (err) {
          console.error('[send] could not resolve the current image route:', err);
          return retainDraftWithError('Could not verify the current model before sending this image. Your text and attachments are still in the composer; check the connection and try again.');
        }
      }
      console.log('[send] total files:', files.length,
        'types:', files.map(f => `${f.name}(type="${f.type}")`));
      try {
        setAttachmentStatus(files.length === 1 ? 'Uploading attachment…' : `Uploading ${files.length} attachments…`);
        const uploaded = await api.uploadAttachments(sessionId, files);
        attachmentRefs.push(...uploaded.attachments.map(a => ({ id: a.id, filename: a.filename })));
      } catch (err) {
        // Upload is additive: retain the existing Reader/inline-image
        // fail-open behavior when an older daemon has no upload route, but do
        // not make the durability loss invisible to either user or agent.
        console.error('[attachments] upload failed; continuing without durable refs:', err);
        attachmentWarnings.push(
          '⚠️ Durable attachment upload failed; attached content is available for this turn only.',
        );
      }
      const visualImages: File[] = [];
      // Fast path: a vision-capable chat model gets images as native image
      // blocks in this same turn. No OCR pre-pass, no Reader round trip.
      const nativeVision = chatModelSupportsVision(modelName,
        selectedRoute?.model === modelName ? selectedRoute : null);
      let explicitTextOnly = selectedRoute?.supports_image_input === false;
      const nativeImages: File[] = nativeVision ? files.filter(f => f.type.startsWith('image/')) : [];
      const readerFiles = files.filter(f => !nativeImages.includes(f));
      if (nativeImages.length > 0) {
        if (!expectedChatRoute) {
          return retainDraftWithError('Could not verify the selected model route for this image. Your full draft and attachments are still in the composer; retry when the model route is available.');
        }
        setAttachmentStatus(nativeImages.length === 1 ? 'Preparing image…' : `Preparing ${nativeImages.length} images…`);
        try {
          const prepared = await Promise.all(nativeImages.map(f => prepareImageForVision(f)));
          images = prepared.map(p => ({ data: p.data, mime_type: p.mime_type }));
          attachmentWarnings.push(IMAGE_UNTRUSTED_NOTE);
        } catch (err) {
          console.error('[send] native image prepare failed:', err);
          return retainDraftWithError('Could not prepare this image within the vision size limit. Your full draft and attachments are still in the composer; resize the image or try again.');
        }
      }
      if (readerFiles.some(f => f.type.startsWith('image/'))) {
        setAttachmentStatus('This model cannot see images, so the text in the image is read first (OCR)…');
      } else if (readerFiles.length > 0) {
        setAttachmentStatus('Reading the attached file…');
      }
      for (const f of readerFiles) {
        const isImage = f.type.startsWith('image/');
        try {
          const d = await readerIngest(f);
          if (isImage && d.is_visual) {
            // Sparse/low-confidence text → the agent needs to see the image.
            // Any OCR that did land still rides in the digest.
            console.log('[reader] visual image, falling through to vision:', f.name);
            visualImages.push(f);
          } else {
            console.log('[reader] ingested', f.name, '→', d.token_count, 'tok extracted');
          }
          if (d.summary.trim()) {
            digests.push({
              name: f.name,
              summary: d.summary,
              recall_query: d.recall_query,
              ocr: isImage,
            });
          } else if (isImage && d.is_visual) {
            // Keep the fallback explicit when Vision found no usable text;
            // otherwise Henry receives only pixels with no indication that OCR
            // was attempted or why the image is being passed through.
            digests.push({
              name: f.name,
              summary: '(no readable text detected; inspect the attached image visually)',
              recall_query: '',
              ocr: true,
            });
          }
        } catch (err) {
          if (isImage) {
            // Fail-open: never lose the user's image if the Reader is unavailable.
            console.error('[reader] image ingest failed, falling back to image:', f.name, err);
            visualImages.push(f);
          } else {
            // A document the Reader couldn't read — surface it rather than drop
            // it silently (the old behavior). No base64 path for documents.
            // The daemon's error body carries an honest reason (#468, e.g.
            // "couldn't read this PDF cleanly — … font-encoding issue");
            // show it so neither the user nor the agent mistakes a failed
            // extraction for readable content.
            console.error('[reader] document ingest failed:', f.name, err);
            const reason =
              err instanceof Error && err.message && !err.message.startsWith('reader ingest HTTP')
                ? err.message
                : 'could not extract text from this file';
            digests.push({
              name: f.name,
              summary: `(extraction failed: ${reason})`,
              recall_query: '',
              ocr: false,
            });
          }
        }
      }
      if (imageFiles.length > 0) {
        let fresh: { route: ResolvedModelRoute | null; model: string | null };
        try { fresh = await refreshChatRoute(); }
        catch (err) {
          console.error('[send] could not recheck the image route:', err);
          return retainDraftWithError('The selected model could not be rechecked after image preparation. Your full draft and attachments are still in the composer; retry when the model route is available.');
        }
        const routeChanged = routeKey(fresh.route, fresh.model) !== routeKey(selectedRoute, modelName);
        const refreshedTextOnly = fresh.route?.supports_image_input === false;
        if (routeChanged || refreshedTextOnly && nativeImages.length > 0) {
          return retainDraftWithError('The selected model changed while this image was being prepared. Your full draft and attachments are still in the composer; review the model and send again.');
        }
        explicitTextOnly ||= refreshedTextOnly;
        selectedRoute = fresh.route;
        modelName = fresh.model;
        expectedChatRoute = selectedRoute ? { provider: selectedRoute.provider, model: selectedRoute.model } : undefined;
      }

      if (visualImages.length > 0 && explicitTextOnly) {
        return retainDraftWithError('This model is text-only and OCR could not read enough to continue safely. No image pixels were sent. Your full draft and image are still in the composer; switch to an image-capable model and resend.');
      }

      if (visualImages.length > 0 && !explicitTextOnly) {
        if (!expectedChatRoute) {
          return retainDraftWithError('Could not verify the selected model route for this image. Your full draft and attachments are still in the composer; retry when the model route is available.');
        }
        try {
          const prepared = await Promise.all(visualImages.map(f => prepareImageForVision(f)));
          images = [...(images ?? []), ...prepared.map(p => ({ data: p.data, mime_type: p.mime_type }))];
        } catch (err) {
          console.error('[send] reader-fallback image prepare failed:', err);
          return retainDraftWithError('Could not prepare this image within the vision size limit. Your full draft and attachments are still in the composer; resize the image or try again.');
        }
      }
    }

    // Fold any Reader digests into the outgoing text. Screenshots send the
    // full OCR; documents send a gist + recall handle.
    let outgoingText = text;
    let attachedText: string | undefined;
    const attachmentBlock = attachmentRefs.length > 0
      ? attachmentRefs.map(a => `📎 ${a.filename} [attachment:${a.id}]`).join('\n')
      : '';
    const attachmentWarningBlock = attachmentWarnings.join('\n');
    if (digests.length > 0 || attachmentBlock || attachmentWarningBlock) {
      const block = digests
        .map(d => {
          const body = d.ocr ? `OCR:\n${d.summary}` : d.summary;
          return d.recall_query
            ? `📎 ${d.name} — ${body} (recall: "${d.recall_query}")`
            : `📎 ${d.name} — ${body}`;
        })
        .join('\n');
      const combinedBlock = [attachmentBlock, attachmentWarningBlock, block].filter(Boolean).join('\n');
      // Replace the bare "(file upload)" placeholder ChatInput sends for
      // file-only messages; otherwise append.
      outgoingText = !text || text === '(file upload)' ? combinedBlock : `${text}\n\n${combinedBlock}`;
      // What the app fetched for the person (OCR, document text) is NOT their
      // words: it travels as a second text block, after the typed text.
      attachedText = combinedBlock;
    }

    // A route may have changed while attachment extraction was in flight.
    // Abort before adding a user bubble or dispatching on a route that was
    // just refused; the composer restores the submission scoped to its session.
    if (_chatSessionSelectionEpoch !== selectionEpoch || get().chatSessionId !== sessionId) {
      return restoreForSession(sessionId);
    }
    // A picker write may have settled while Reader/OCR or image preparation
    // was running. Recheck this session's effective route before dispatch.
    if (files?.some(file => file.type.startsWith('image/'))) {
      try {
        let finalRoute: ResolvedModelRoute;
        while (true) {
          if (_chatRoutePendingCount > 0) {
            if (!(await waitForPendingChatRoute())) return retainDraft();
          }
          if (_chatRouteLastRefusedEpoch > sendRouteEpoch) return retainDraft();
          const routeEpoch = _chatRouteWriteEpoch;
          finalRoute = await api.getSessionChatRoute(sessionId);
          if (_chatSessionSelectionEpoch !== selectionEpoch || get().chatSessionId !== sessionId) {
            return restoreForSession(sessionId);
          }
          if (routeEpoch !== _chatRouteWriteEpoch || _chatRoutePendingCount > 0) continue;
          if (_chatRouteLastRefusedEpoch > sendRouteEpoch) return retainDraft();
          set({ currentModel: finalRoute.model, chatResolvedRoute: finalRoute });
          break;
        }
        if ((expectedChatRoute && (expectedChatRoute.provider !== finalRoute.provider
          || expectedChatRoute.model !== finalRoute.model))
          || finalRoute.supports_image_input === false && images?.length) {
          return retainDraftWithError('The selected model changed while this image was being prepared. Your full draft and attachments are still in the composer; review the model and send again.');
        }
        expectedChatRoute = { provider: finalRoute.provider, model: finalRoute.model };
      } catch (err) {
        console.error('[send] could not verify the final session route:', err);
        return retainDraftWithError('The selected model could not be rechecked after image preparation. Your full draft and attachments are still in the composer; retry when the model route is available.');
      }
    }
    // Text-only sends also wait for picker operations started during session
    // creation or attachment work. Refusals must restore the draft before any
    // user bubble is committed.
    while (true) {
      if (_chatRoutePendingCount > 0 && !(await waitForPendingChatRoute())) return retainDraft();
      if (_chatRouteLastRefusedEpoch > sendRouteEpoch) return retainDraft();
      const stableEpoch = _chatRouteWriteEpoch;
      if (stableEpoch === _chatRouteWriteEpoch && _chatRoutePendingCount === 0) break;
    }
    if (_chatSessionSelectionEpoch !== selectionEpoch || get().chatSessionId !== sessionId) {
      return restoreForSession(sessionId);
    }
    setAttachmentStatus(null);

    // Add user message to chat — includes inline images for rendering in the bubble
    const userMsg: ChatMessage = {
      id: `msg-${Date.now()}`,
      role: 'user',
      content: outgoingText,
      timestamp: new Date().toISOString(),
      images: images?.map(img => ({ data: img.data, mimeType: img.mime_type })),
    };
    set(s => ({ chatMessages: [...s.chatMessages, userMsg], chatSendNonce: s.chatSendNonce + 1 }));

    console.log('[send] before api.sendReply — text length:', outgoingText.length, 'images count:', images?.length ?? 0, 'digests:', digests.length);

    // Create streaming placeholder
    const streamMsgId = `msg-${Date.now()}-stream`;
    set(s => ({
      isStreaming: true,
      chatHistoryLoaded: true,
      _textBreakPending: false,
      _thinkingBreakPending: false,
      _streamingMessageId: streamMsgId,
      chatMessages: [...s.chatMessages, {
        id: streamMsgId,
        role: 'assistant' as const,
        content: '',
        timestamp: new Date().toISOString(),
      }],
    }));
    // Keep this reservation until the reply POST hands off its request id;
    // ownership prevents an older turn's finally block from releasing a newer send.
    try {
      // Fire-and-forget: the turn streams on the SSE channel. Capture the
      // request_id it returns so the Stop button can cancel THIS turn.
      const { request_id } = await api.sendReply(
        sessionId,
        // Typed text goes alone in the first text block; the attachment digest
        // rides in a second one. A composed send is just its text.
        origin === 'typed' && attachedText ? (!text || text === '(file upload)' ? '(file upload)' : text) : outgoingText,
        images,
        capturedAppContext,
        attachmentRefs.map(attachment => attachment.id),
        origin,
        origin === 'typed' ? attachedText : undefined,
        expectedChatRoute,
      );
      if (_chatSessionSelectionEpoch === selectionEpoch && get().chatSessionId === sessionId
        && get()._streamingMessageId === streamMsgId) set({ _activeRequestId: request_id });
      return true;
    } catch (err) {
      console.error('[send] api.sendReply FAILED:', err);
      if (_chatSessionSelectionEpoch === selectionEpoch && get().chatSessionId === sessionId
        && get()._streamingMessageId === streamMsgId) {
        streamBuffer.flush();
        set(s => ({
          isStreaming: false,
          _streamingMessageId: null,
          _activeRequestId: null,
          chatMessages: [...s.chatMessages.filter(m => m.id !== streamMsgId && !(expectedChatRoute && m.id === userMsg.id)), {
            id: `msg-${Date.now()}-err`, role: 'system' as const,
            content: `Failed: ${err instanceof Error ? err.message : 'Unknown error'}`,
            timestamp: new Date().toISOString(),
          }],
        }));
      }
      return restoreForSession(sessionId);
    }
    } finally {
      // Idempotent: the reservation is normally released when the streaming
      // placeholder takes ownership, and every early exit releases it here.
      releaseSendSlot();
    }
  },

  /**
   * Interrupt the in-flight turn. POSTs /sessions/{id}/cancel with the active
   * request_id and acts on the daemon's HONEST answer:
   *
   * {cancelled:true} — a live request's token was cancelled; the daemon
   * publishes a terminal Finish { reason: "stop" }, so the UI settles on the
   * normal stream path (the Finish handler flips isStreaming off + rehydrates
   * the transcript). That same Finish is when the daemon frees the session's
   * single request slot, so we deliberately keep isStreaming true until it
   * lands — resetting early would let the next send race the slot (400
   * "already has an active request").
   *
   * {cancelled:false} — the daemon knows nothing about that request_id (the
   * turn already ended, or the daemon restarted and the request evaporated).
   * NO terminal frame is ever coming for it, so waiting would wedge the
   * composer + spin the Stop button forever — reconcile to idle right here.
   *
   * If the POST itself throws the agent is still alive, so we propagate rather
   * than lie that it stopped (the caller re-enables Stop to allow a retry).
   * Returns false when nothing was cancelled — including the brief window
   * after a send where isStreaming is already true but the request_id hasn't
   * come back yet — so the caller can drop its "stopping" affordance.
   */
  stopStreaming: async () => {
    const state = get();
    const { chatSessionId, _activeRequestId, isStreaming } = state;
    if (!isStreaming || !chatSessionId || !_activeRequestId) return false;
    const attempt: ExplicitStopAttempt = {
      id: ++_explicitStopAttemptId,
      sessionId: chatSessionId,
      requestId: _activeRequestId,
      streamMessageId: state._streamingMessageId,
      turnEpoch: _sessionMessagesTurnEpoch,
      cancelConfirmed: null,
      finishObserved: false,
    };
    set({ _explicitStopAttempt: attempt });

    let cancelled: boolean;
    try {
      ({ cancelled } = await api.cancelReply(chatSessionId, _activeRequestId));
    } catch (error) {
      if (get()._explicitStopAttempt?.id === attempt.id) set({ _explicitStopAttempt: null });
      throw error;
    }

    const current = get();
    const currentAttempt = current._explicitStopAttempt;
    if (currentAttempt?.id !== attempt.id) return cancelled;

    if (!cancelled) {
      // The daemon says this request is already gone. Preserve the existing
      // recovery for the same still-current turn, but a delayed response must
      // never clear or reveal a newer session/turn.
      const stillCurrent = current.chatSessionId === attempt.sessionId
        && current._activeRequestId === attempt.requestId
        && current.isStreaming
        && current._streamingMessageId === attempt.streamMessageId
        && _sessionMessagesTurnEpoch === attempt.turnEpoch;
      if (stillCurrent) {
        streamBuffer.flush();
        set({
          isStreaming: false,
          _streamingMessageId: null,
          _activeRequestId: null,
          _explicitStopAttempt: null,
        });
      } else {
        set({ _explicitStopAttempt: null });
      }
      return false;
    }

    const confirmed = { ...currentAttempt, cancelConfirmed: true };
    if (confirmed.finishObserved) {
      const stillCurrentTurn = current.chatSessionId === attempt.sessionId
        && !current.isStreaming
        && current._activeRequestId === null
        && current._streamingMessageId === null
        && _sessionMessagesTurnEpoch === attempt.turnEpoch;
      set({ _explicitStopAttempt: null });
      if (stillCurrentTurn) {
        // Finish may beat the cancel response. Reconcile again only after the
        // daemon confirms cancellation and only while this turn still owns the
        // view; this cannot overwrite a later send/session switch.
        void get().loadSessionMessages(attempt.sessionId, {
          retainMessageId: attempt.streamMessageId ?? undefined,
        });
      }
      return true;
    }
    set({ _explicitStopAttempt: confirmed });
    return true;
  },

  /**
   * Decision Inbox deep-link (#303). Open a FRESH chat session (so the
   * discussion isn't tangled with prior chat), focus the chat panel, then send
   * a seed opener. The decision id rides app_context.view_state (set transiently
   * via discussSeedDecisionId → buildAppContext); the daemon loads the decision
   * authoritatively and injects its full context, so the agent's reply opens
   * already knowing the goal, proposal, and reasoning — not a cold "what's up?".
   */
  discussDecision: async (decisionId: string, headline: string) => {
    // "Discuss with Aria" reads as "open a discussion", and it is: what it does
    // NOT say is that it swaps the whole chat out from under you. Whatever
    // conversation was on screen — mid-stream, possibly mid-answer — is
    // replaced by a fresh session. Nothing was destroyed (the old session is in
    // Sessions), but nothing said that either, so the visible effect was a chat
    // that vanished when you pressed a button about something else.
    const previousSessionId = get().chatSessionId;
    const selectionEpoch = _chatSessionSelectionEpoch;
    let sessionId: string;
    try {
      const session = await api.createSession();
      sessionId = session.id;
    } catch (err) {
      // A dead button on a labelled control is not an outcome. Say it failed.
      set({
        discussNotice: {
          tone: 'error',
          text: `Couldn't start that conversation — ${err instanceof Error ? err.message : 'the daemon did not answer'}.`,
        },
      });
      return false;
    }
    if (selectionEpoch !== _chatSessionSelectionEpoch || get().chatSessionId !== previousSessionId) return false;
    if (previousSessionId && previousSessionId !== sessionId) {
      set({
        discussNotice: {
          tone: 'info',
          text: 'Started a new conversation about this decision. The chat you were in is saved under Sessions.',
        },
      });
    }
    ++_chatSessionSelectionEpoch;
    get().disconnectSession();
    set({ chatSessionId: sessionId, chatSessionRouteEvidence: false, chatMessages: [], pendingSkillProposal: null, isStreaming: false, _streamingMessageId: null, _activeRequestId: null, _explicitStopAttempt: null, attachmentStatus: null });
    try { localStorage.setItem('permagent-chat-session-id', sessionId); } catch { /* */ }
    get().connectSession(sessionId);
    get().setActivePanel('chat');
    get().openChatDock(); // dock-first: the discussion must be visible immediately
    // Seed turn carries the decision id; clear it after so later turns don't re-send
    // (the daemon's injected context persists for the session after the first turn).
    set({ discussSeedDecisionId: decisionId });
    try {
      await get().sendMessage(`I'd like to talk through this decision: "${headline}".`, undefined, { origin: 'composed' });
    } finally {
      set({ discussSeedDecisionId: null });
    }
    return true;
  },

  startFreshChatSession: async (notice: string) => {
    const previousSessionId = get().chatSessionId;
    const selectionEpoch = _chatSessionSelectionEpoch;
    let sessionId: string;
    try {
      sessionId = (await api.createSession()).id;
    } catch (err) {
      set({
        discussNotice: {
          tone: 'error',
          text: `Couldn't start a new conversation — ${err instanceof Error ? err.message : 'the daemon did not answer'}.`,
        },
      });
      return null;
    }
    if (selectionEpoch !== _chatSessionSelectionEpoch || get().chatSessionId !== previousSessionId) return null;
    if (previousSessionId && previousSessionId !== sessionId) {
      set({ discussNotice: { tone: 'info', text: notice } });
    }
    ++_chatSessionSelectionEpoch;
    get().disconnectSession();
    set({ chatSessionId: sessionId, chatSessionRouteEvidence: false, chatMessages: [], pendingSkillProposal: null, isStreaming: false, _streamingMessageId: null, _activeRequestId: null, _explicitStopAttempt: null, attachmentStatus: null });
    try { localStorage.setItem('permagent-chat-session-id', sessionId); } catch { /* */ }
    await get().connectSession(sessionId);
    return sessionId;
  },

  discussNotice: null,
  clearDiscussNotice: () => set({ discussNotice: null }),

  switchToSession: async (sessionId: string) => {
    ++_chatSessionSelectionEpoch;
    get().disconnectSession();
    set({ chatSessionId: sessionId, chatSessionRouteEvidence: false, chatMessages: [], pendingSkillProposal: null, isStreaming: false, _streamingMessageId: null, _activeRequestId: null, _explicitStopAttempt: null, attachmentStatus: null });
    try { localStorage.setItem('permagent-chat-session-id', sessionId); } catch { /* */ }
    await get().loadSessionMessages(sessionId);
    // A 404 inside loadSessionMessages disowns the id (the session is gone);
    // don't open an SSE channel to a session the store no longer owns — the
    // reconnect loop keys off chatSessionId and would die silently (C8).
    // Transient failures KEEP the id (inline error + retry), so we still
    // connect: the turn stream works even while history is unloaded.
    if (get().chatSessionId === sessionId) {
      get().connectSession(sessionId);
    }
  },

  deleteSession: async (sessionId: string) => {
    // api.deleteSession throws on a non-2xx (it used to resolve on a 500, and
    // the old unconditional clear below then blanked the OPEN conversation for
    // a session the daemon never deleted). State clears only after a confirmed
    // delete; failures propagate so the caller can surface them (SessionsList's
    // ConfirmDialog stays open with the reason on it) without losing the user's
    // open chat.
    try {
      await api.deleteSession(sessionId);
    } catch (e) {
      console.error('Failed to delete session:', e);
      throw e;
    }
    // A deleted conversation cannot own files, a late failed send or a live
    // stream. Leave every other conversation's draft and connection intact.
    get().forgetDeletedVoiceSession(sessionId);
    const wasOpen = get().chatSessionId === sessionId;
    if (wasOpen) {
      ++_chatSessionSelectionEpoch;
      get().disconnectSession();
    }
    set(s => {
      const key = chatDraftKey(sessionId);
      const chatDraftsBySession = { ...s.chatDraftsBySession };
      const pendingChatDraftsBySession = { ...s.pendingChatDraftsBySession };
      const draftKey = chatDraftKey(wasOpen ? null : s.chatSessionId);
      delete chatDraftsBySession[key];
      delete pendingChatDraftsBySession[key];
      return {
        chatDraftsBySession, pendingChatDraftsBySession,
        sessions: s.sessions.filter(session => session.id !== sessionId),
        ...(s.chatDraftSessionKey === key ? {
          chatDraft: chatDraftsBySession[draftKey] ?? { text: '', files: [] }, chatDraftSessionKey: draftKey,
        } : {}),
        ...(wasOpen ? {
          chatSessionId: null, chatSessionRouteEvidence: false, chatMessages: [], attachmentStatus: null,
          pendingSkillProposal: null, isStreaming: false, _streamingMessageId: null, _activeRequestId: null,
          _explicitStopAttempt: null, sessionLoadError: null,
        } : {}),
      };
    });
    if (wasOpen) {
      try { localStorage.removeItem('permagent-chat-session-id'); } catch { /* */ }
    }
    // loadSessions never throws (it latches sessionsError internally), so a
    // refresh hiccup here cannot masquerade as a failed delete.
    await get().loadSessions();
  },

  renameSession: async (sessionId: string, name: string) => {
    try {
      await apiFetch<unknown>(
        `/api/sessions/${encodeURIComponent(sessionId)}/name`,
        { method: 'PUT', body: JSON.stringify({ name }) },
      );
      await get().loadSessions();
      return true;
    } catch (e) {
      console.error('Failed to rename session:', e);
      return false;
    }
  },

  // Skills
  skills: [],
  skillsLoading: false,
  skillsError: null,
  selectedSkillId: null,
  setSelectedSkillId: (id) => set({ selectedSkillId: id }),
  loadSkills: async () => {
    const generation = ++skillsLoadGeneration;
    set({ skillsLoading: true, skillsError: null });
    try {
      // A read that never answers must not pin the Learned list on "Loading…".
      const skills = await readWithDeadline(signal => api.getSkills(signal));
      if (generation !== skillsLoadGeneration) return;
      set({ skills: skills as SkillState[], skillsLoading: false, skillsError: null });
    } catch (e) {
      if (generation !== skillsLoadGeneration) return;
      // The old line was `set({ skills: [] })` — a failed fetch rendered as the
      // well-written "no skills yet" invitation, telling a user whose daemon
      // was down that their agent had never learned anything.
      set({
        skillsLoading: false,
        skillsError: e instanceof Error ? e.message : 'the daemon did not answer',
      });
    }
  },

  deleteSkill: async (id) => {
    try {
      await api.deleteSkill(id);
      // A list fetched before this write must never resurrect the skill.
      ++skillsLoadGeneration;
      set(s => ({
        skillsLoading: false,
        skills: s.skills.filter(sk => sk.id !== id),
        selectedSkillId: s.selectedSkillId === id ? null : s.selectedSkillId,
      }));
      return true;
    } catch (e) {
      // A swallowed error here used to leave the skill in the list with no
      // explanation anywhere on screen. The caller renders the failure.
      console.error('Failed to delete skill:', e);
      return false;
    }
  },

  updateSkill: async (id, updates) => {
    try {
      const updated = await api.updateSkill(id, updates);
      ++skillsLoadGeneration;
      set(s => ({
        skillsLoading: false,
        skills: s.skills.map(sk => sk.id === id ? { ...sk, ...updated } : sk),
      }));
      return true;
    } catch (e) {
      console.error('Failed to update skill:', e);
      return false;
    }
  },

  // Skill proposals
  pendingSkillProposal: null,
  proposals: [],
  saveSkillProposal: async () => {
    const proposal = get().pendingSkillProposal;
    if (!proposal) return false;
    try {
      const saved = await api.createSkill({
        name: proposal.description.slice(0, 64).replace(/\s+/g, '-').toLowerCase(),
        description: proposal.description,
        toolUsed: proposal.tool_used,
        argumentShapeHash: proposal.argument_shape_hash,
        definitionJson: { source_task_ids: proposal.source_task_ids },
        sourceTaskId: proposal.source_task_ids[0] || null,
      });
      set({ pendingSkillProposal: null, selectedSkillId: saved.id, activePanel: 'skills' });
      get().loadSkills();
      get().loadProposals();
      return true;
    } catch (e) {
      // Save-as-Skill is one of only two creation paths into the whole
      // feature; a silent failure here reads exactly like a dead button.
      console.error('Failed to save skill:', e);
      return false;
    }
  },
  dismissSkillProposal: async () => {
    const proposal = get().pendingSkillProposal;
    if (!proposal) return;
    set({ pendingSkillProposal: null });
    try {
      await api.dismissSkillProposal(proposal.argument_shape_hash);
    } catch (e) {
      // Restore the banner if persistence failed so it doesn't vanish and resurrect.
      set({ pendingSkillProposal: proposal });
      throw e;
    }
  },
  loadProposals: async () => {
    const requestGeneration = ++proposalsLoadGeneration;
    const sessionAtStart = get().chatSessionId;
    try {
      const data = await api.getSkillProposals();
      const proposals: SkillProposal[] = data.map(p => ({
        description: p.description,
        tool_used: p.toolUsed,
        argument_shape_hash: p.argumentShapeHash,
        occurrence_count: p.occurrenceCount,
        source_task_ids: p.sourceTaskIds,
        source_session_ids: p.sourceSessionIds,
        timestamp: new Date().toISOString(),
      }));
      // A proposal list is user-global for the Automate library, but the chat
      // banner belongs only to a session that contributed a source task. Drop
      // stale in-flight responses after navigation so an old session's fetch
      // cannot repaint its banner over a newly opened chat.
      if (requestGeneration !== proposalsLoadGeneration || get().chatSessionId !== sessionAtStart) return;
      set({ proposals });
      const currentProposal = sessionAtStart
        ? proposals.find(p => p.source_session_ids?.includes(sessionAtStart)) ?? null
        : null;
      set({ pendingSkillProposal: currentProposal });
    } catch (e) {
      // NOT `set({ proposals: [] })`. `loadSkills` above already learned this:
      // a failed refresh must not blank a list that loaded fine a minute ago,
      // because "no proposals" and "we couldn't ask" look identical on screen
      // and only one of them is true. Nothing here claims an empty list, so
      // the honest failure is to keep what we have and say so in the log.
      console.error('Failed to load skill proposals:', e);
    }
  },
  saveProposal: async (proposal: SkillProposal) => {
    try {
      await api.createSkill({
        name: proposal.description.slice(0, 64).replace(/\s+/g, '-').toLowerCase(),
        description: proposal.description,
        toolUsed: proposal.tool_used,
        argumentShapeHash: proposal.argument_shape_hash,
        definitionJson: { source_task_ids: proposal.source_task_ids },
        sourceTaskId: proposal.source_task_ids[0] || null,
      });
      // Auto-dismiss banner if it matches the same hash
      const pending = get().pendingSkillProposal;
      if (pending && pending.argument_shape_hash === proposal.argument_shape_hash) {
        set({ pendingSkillProposal: null });
      }
      get().loadSkills();
      get().loadProposals();
      return true;
    } catch (e) {
      // A swallowed error here used to resolve like a success, leaving the
      // proposal card on screen with no explanation. The caller renders the
      // failure; resolving `false` also keeps the tick off it.
      console.error('Failed to save proposal:', e);
      return false;
    }
  },
  dismissProposal: async (argumentShapeHash: string) => {
    const prevProposals = get().proposals;
    const prevPending = get().pendingSkillProposal;
    set(s => ({
      proposals: s.proposals.filter(p => p.argument_shape_hash !== argumentShapeHash),
      pendingSkillProposal: s.pendingSkillProposal?.argument_shape_hash === argumentShapeHash
        ? null : s.pendingSkillProposal,
    }));
    try {
      await api.dismissSkillProposal(argumentShapeHash);
    } catch (e) {
      // Roll back on failure and propagate so Button's shake + toast alerts the user.
      set({ proposals: prevProposals, pendingSkillProposal: prevPending });
      throw e;
    }
  },

  // Sessions
  sessions: [],
  sessionsError: false,
  sessionsLoading: false,
  loadSessions: async () => {
    const generation = ++sessionsLoadGeneration;
    set({ sessionsLoading: true, sessionsError: false });
    // #341 instrumentation: time fetch+parse vs the map+store-commit (which
    // triggers the React re-render of the session list). The map projects away
    // the heavy JSON columns (extension_data/recipe_json/model_config_json) the
    // list never uses — they cost transfer + parse but are discarded here.
    const t0 = performance.now();
    try {
      const sessions = await api.getSessions();
      if (generation !== sessionsLoadGeneration) return;
      const tFetched = performance.now();
      set({
        sessions: sessions.map((s: SessionSummary) => ({
          id: s.id,
          name: s.name,
          created_at: s.created_at,
          updated_at: s.updated_at,
          message_count: s.message_count,
          user_set_name: s.user_set_name,
          session_type: s.session_type,
          working_dir: s.working_dir ?? null,
          schedule_id: s.schedule_id ?? null,
          recipe_title: s.recipe_title ?? null,
          first_user_text: s.first_user_text ?? null,
          goal_id: s.goal_id ?? null,
          goal_title: s.goal_title ?? null,
          goal_project_id: s.goal_project_id ?? null,
          project_id: s.project_id ?? null,
          project_name: s.project_name ?? null,
        })),
        sessionsError: false,
        sessionsLoading: false,
      });
      console.info(
        `[session-perf] loadSessions fetch+parse=${(tFetched - t0).toFixed(1)}ms ` +
          `map+set=${(performance.now() - tFetched).toFixed(1)}ms count=${sessions.length}`,
      );
    } catch {
      // Daemon unreachable ≠ "no sessions yet" — flag the failure so the list
      // renders an inline error + retry instead of the empty state (#568).
      if (generation === sessionsLoadGeneration) set({ sessionsError: true, sessionsLoading: false });
    }
  },

  checkTurnStillRunning: async () => {
    const st = get();
    const sid = st.chatSessionId;
    // While our own reply POST is still in flight the request may not be
    // registered yet (the ActiveRequests handler makes the same exception).
    if (!sid || !st.isStreaming || !st._activeRequestId) return;
    let ids: string[] | undefined;
    try { ids = (await api.getSessionActivity(sid)).active_request_ids; } catch { return; }
    const now = get();
    if (!Array.isArray(ids) || now.chatSessionId !== sid || !now.isStreaming) return;
    const running = ids.filter(id => !recentlyFinished(id));
    if (running.length > 0) {
      // A different request is running than the one we follow, and the turn is
      // not ours: follow the running one and read its rows once, quietly.
      if (!now._streamingMessageId && now._activeRequestId && !running.includes(now._activeRequestId)) {
        const stop = now._explicitStopAttempt;
        set({ _activeRequestId: running[0], ...(stop && stop.requestId !== running[0] ? { _explicitStopAttempt: null } : {}) });
        void get().loadSessionMessages(sid, { quiet: true });
      }
      return;
    }
    // The daemon says the turn is over though no terminal frame reached us (a
    // silent stream, a closed dock, the Finish/cleanup race): end it here.
    const finishedMessageId = now._streamingMessageId;
    noteRequestFinished(now._activeRequestId);
    if (!finishedMessageId) {
      endAdoptedTurnAfterRead(get, set, sid, now._activeRequestId);
      return;
    }
    set(s => ({ isStreaming: false, _streamingMessageId: null, _activeRequestId: null, _explicitStopAttempt: null,
      chatMessages: endLiveCalls(s.chatMessages) }));
    void get().loadSessionMessages(sid, { retainMessageId: finishedMessageId });
  },

  /** Load messages from a session's conversation history.
   *
   *  Failure honesty (C8): only a 404 — the session genuinely no longer
   *  exists — disowns the stored session id. Every other failure (daemon
   *  hiccup, network) is transient: the id is KEPT and the error surfaces
   *  inline via sessionLoadError (MessageList renders it with a Retry —
   *  the #568 lesson), instead of silently discarding a working session and
   *  leaving connectSession running against a disowned id. */
  loadSessionMessages: async (sessionId: string, opts?: { quiet?: boolean; retainMessageId?: string | null }) => {
    // quiet = the live-sync poll (liveSessionSync.ts): a background re-read of
    // the open session that must not flash the loading state, surface a
    // transient failure, or touch anything when nothing changed on the hub.
    const quiet = opts?.quiet === true;
    // A local live placeholder is newer than every persisted snapshot. Finish
    // clears this id before asking for the authoritative settled history.
    if (get()._streamingMessageId) return;
    if (quiet && _nonQuietSessionLoadInFlight) return;
    ++_sessionReadSeq;
    const epoch = quiet ? ++_quietSessionMessagesLoadEpoch : ++_sessionMessagesLoadEpoch;
    const turnEpoch = _sessionMessagesTurnEpoch;
    const selectionEpoch = _chatSessionSelectionEpoch;
    if (!quiet) {
      _nonQuietSessionLoadInFlight = true;
      ++_quietSessionMessagesLoadEpoch;
    }
    const isCurrent = () => get().chatSessionId === sessionId
      && selectionEpoch === _chatSessionSelectionEpoch
      && turnEpoch === _sessionMessagesTurnEpoch
      && (quiet
        ? epoch === _quietSessionMessagesLoadEpoch && !_nonQuietSessionLoadInFlight
        : epoch === _sessionMessagesLoadEpoch);
    if (!quiet) set({ sessionLoadError: null, chatHistoryLoaded: false });
    try {
      const session = await api.getSession(sessionId);
      let loadedTurn: Partial<CommandCenterStore> = {};
      // A reply for a session that is no longer the open one (rapid switch
      // from History), or a quiet read that raced a live turn, is stale: drop
      // it instead of painting another conversation over the open one.
      if (!isCurrent()) return;
      if (get().chatSessionId === sessionId) {
        set({ chatSessionRouteEvidence: !!session.provider_name?.trim() && !!session.model_config?.model_name?.trim() });
        const updated = Date.parse(String((session as { updated_at?: string }).updated_at ?? ''));
        set({ chatSessionUpdatedAt: Number.isFinite(updated) ? updated : null });
        _readsReportTurns = Array.isArray(session.active_request_ids);
        loadedTurn = turnPatchFromSession(get(), session.active_request_ids);
      }
      if (session.conversation && session.conversation.length > 0) {
        const responses = indexToolResponses(session.conversation);
        // Map before filtering so each fallback id keeps its conversation index.
        let msgs = session.conversation
          .map((m, i) => (isToolResultCarrier(m) ? null : daemonMsgToChat(m, i, sessionId, responses)))
          .filter((m): m is ChatMessage => m !== null);
        // A completed stream uses a client-local row id. Keep that React
        // identity only when the daemon has an authoritative row with exactly
        // the same prose; multi-segment turns remain separate authoritative
        // rows, including their tool calls and reasoning.
        const retainedId = opts?.retainMessageId;
        if (retainedId) {
          const live = get().chatMessages.find(m => m.id === retainedId && m.role === 'assistant');
          if (live) {
            let match = -1;
            const liveAnswer = live.content.slice(live.liveAnswerStart ?? 0);
            const lastUser = msgs.reduce((last, m, i) => m.role === 'user' ? i : last, -1);
            for (let i = msgs.length - 1; i >= 0; i--) {
              if (i > lastUser && msgs[i].role === 'assistant' && (msgs[i].content === live.content || (liveAnswer && msgs[i].content === liveAnswer))) {
                match = i;
                break;
              }
            }
            if (match >= 0) {
              msgs = msgs.map((m, i) => i === match
                ? { ...m, id: retainedId, context_attached: live.context_attached ?? m.context_attached }
                : m);
            }
          }
        }
        const sig = syncSignature(sessionId, msgs);
        if (quiet && sig === _lastSyncedSig) {
          if (Object.keys(loadedTurn).length > 0) set(loadedTurn);
          return;
        }
        _lastSyncedSig = sig;
        // The rows and the hold arrive in ONE update: nothing draws between them.
        set({ chatMessages: msgs, ...loadedTurn });
      } else {
        if (quiet && _lastSyncedSig === syncSignature(sessionId, [])) {
          if (Object.keys(loadedTurn).length > 0) set(loadedTurn);
          return;
        }
        _lastSyncedSig = syncSignature(sessionId, []);
        // An empty conversation is a LOADED fact, not an un-set state: leaving
        // chatMessages untouched kept a stale greeting on screen forever for
        // sessions whose turns went down the /voice socket.
        set({ chatMessages: [], ...loadedTurn });
      }
    } catch (err) {
      if (quiet || !isCurrent()) return; // stale/background failures are not errors to show
      if ((err as { status?: number }).status === 404) {
        // Session no longer exists — clear the stale ID and start fresh.
        console.warn('Session not found, will create new on next message');
        ++_chatSessionSelectionEpoch;
        set({ chatMessages: [], chatSessionId: null, chatSessionRouteEvidence: false });
        try { localStorage.removeItem('permagent-chat-session-id'); } catch { /* */ }
      } else {
        console.error('Failed to load session messages:', err);
        set({
          sessionLoadError: err instanceof Error && err.message
            ? err.message
            : 'Could not reach the agent',
        });
      }
    } finally {
      if (!quiet && epoch === _sessionMessagesLoadEpoch && turnEpoch === _sessionMessagesTurnEpoch
        && selectionEpoch === _chatSessionSelectionEpoch) {
        _nonQuietSessionLoadInFlight = false;
        set({ chatHistoryLoaded: true });
      }
    }
  },

  // Event filters
  eventTypeFilter: '',
  setEventTypeFilter: (type) => set({ eventTypeFilter: type }),

  clearEvents: () => set({ events: [] }),

  loadEvents: async () => {
    // Events come through per-session SSE; no separate REST endpoint
  },

  /** Handle a per-session SSE event (Message, Error, Finish from reply stream) */
  handleSessionEvent: (data: SSEEvent, lastEventId?: string) => {
    // Publish transport metadata together. Hidden text may be deferred, but
    // the replay cursor, trace (including tool calls) and meter stay current.
    const ts = costFromFrame(data);
    const rec = lastEventId !== undefined ? sessionFrameToRecord(data) : null;
    if (ts || rec || lastEventId) {
      set(s => ({
        ...(lastEventId ? { _lastEventId: lastEventId } : {}),
        ...(rec ? { events: appendTraceRecord(s.events, rec, MAX_EVENTS_BUFFER) } : {}),
        ...(ts ? { liveTokens: ts } : {}),
      }));
    }
    if (data.type !== 'Message') streamBuffer.flush();
    _lastFrameAt = Date.now();

    switch (data.type) {
      case 'ActiveRequests': {
        // On EVERY (re)connect the daemon lists this session's in-flight
        // requests — the truth signal in both directions (C1/C4):
        //
        // Non-empty ⇒ a turn IS live server-side. Adopt the id AND flip
        // isStreaming on, so a window that attached mid-turn (reload, detached
        // dock) shows an honest composer + Stop button instead of an idle
        // input whose send would 400 ("already has an active request").
        // try_register_request enforces a single active request, so the first
        // id is the Stop target. _streamingMessageId is left alone: if this
        // window started the turn its placeholder keeps streaming; a freshly
        // attached window has none and settles on the Finish rehydrate (the
        // StreamingIndicator covers the meantime).
        //
        // EMPTY ⇒ the daemon says nothing is running. If we believe a turn is
        // live, it died without a terminal frame (daemon restart mid-turn:
        // fresh bus, empty replay — no Finish/Error is ever coming) — clear
        // streaming state or the composer stays "Agent is responding…"
        // forever. Sole exception: while our own reply POST is still in
        // flight (isStreaming set, request_id not yet returned) the server
        // may simply not have registered the request yet — don't let a
        // racing reconnect kill a turn that is being born.
        const ids = (data as { type: string; request_ids?: string[] }).request_ids;
        const running = (ids ?? []).filter(id => !recentlyFinished(id));
        if (running.length > 0) {
          const currentStop = get()._explicitStopAttempt;
          set({
            ...adoptRunningTurn(get(), running[0]),
            _activeRequestId: running[0],
            ...(currentStop && currentStop.requestId !== running[0] ? { _explicitStopAttempt: null } : {}),
          });
        } else {
          set({ chatActiveKnown: true, _holdAttachPending: false });
          const { isStreaming, _activeRequestId } = get();
          const replyPostInFlight = isStreaming && !_activeRequestId;
          if (!replyPostInFlight) {
            set(st => ({ isStreaming: false, _streamingMessageId: null, _activeRequestId: null, _explicitStopAttempt: null, chatMessages: endLiveCalls(st.chatMessages) }));
          }
        }
        break;
      }
      case 'Message': {
        const msg = (data as { type: string; message: DaemonMessage }).message;
        // Tool results ride user-role frames; requests ride assistant frames.
        // Either one ends the current text segment — the next delta owes the
        // reader a paragraph break (matches how the settled transcript joins
        // stored segments, so nothing snaps into shape on Finish).
        const plainDelta = msg.role === 'assistant' && msg.content.length === 1
          && (msg.content[0].type === 'text' || msg.content[0].type === 'thinking');
        if (!plainDelta) streamBuffer.flush();
        const toolActivity = hasToolActivity(msg);
        if (msg.role === 'assistant') {
          const delta = extractText(msg);
          const thinkingDelta = extractThinking(msg);
          const streamMsgId = get()._streamingMessageId;
          // A notice-only frame carries no text and no thinking, so the append
          // below never ran and the daemon's explanation ("out of credit")
          // vanished — the turn just ended in silence. Surface it on the
          // message being streamed, or as a standalone notice when the frame
          // arrives with no placeholder to hang it on (reconnect mid-turn).
          const notice = extractSystemNotice(msg);
          if (notice) {
            set(s => {
              const onStream = streamMsgId && s.chatMessages.some(m => m.id === streamMsgId);
              if (onStream) {
                return {
                  chatMessages: s.chatMessages.map(m =>
                    m.id === streamMsgId ? { ...m, notice } : m),
                };
              }
              // Replay sends the whole session again; a notice already shown
              // must not stack up one copy per reconnect.
              const last = s.chatMessages[s.chatMessages.length - 1];
              if (last?.notice?.text === notice.text) return {};
              return {
                chatMessages: [...s.chatMessages, {
                  id: `msg-${Date.now()}-notice`,
                  role: 'system' as const,
                  content: '',
                  timestamp: new Date().toISOString(),
                  notice,
                }],
              };
            });
          }
          if (streamMsgId && (delta || thinkingDelta)) {
            if (plainDelta) streamBuffer.push(get().chatSessionId, streamMsgId, delta, thinkingDelta);
            else appendStreamDelta(get().chatSessionId, streamMsgId, delta, thinkingDelta);
          }
        }
        if (toolActivity) set({ _textBreakPending: true, _thinkingBreakPending: true });
        // A tool call is shown the moment it starts and gets its result when the
        // response frame lands (the Finish rehydrate below replaces both with the
        // authoritative copy). Requests ride the streaming assistant message;
        // responses ride user-role frames and are joined by tool-request id.
        if (toolActivity) {
          const requests = msg.content.filter(c => c.type === 'toolRequest') as Array<{ type: string; id?: string; toolCall?: unknown }>;
          const responses = msg.content.filter(c => c.type === 'toolResponse') as Array<{ type: string; id?: string; toolResult?: unknown }>;
          // A call parked for the owner's approval: the stream says so with a
          // confirmation request (or its action-required form) naming the call.
          const confirmations = new Set<string>();
          const prompts = new Map<string, string>();
          for (const c of msg.content) {
            const x = c as { type: string; id?: string; prompt?: unknown; data?: { actionType?: string; id?: string; prompt?: unknown } };
            if (x.type === 'toolConfirmationRequest' && x.id) {
              confirmations.add(x.id);
              if (typeof x.prompt === 'string' && x.prompt) prompts.set(x.id, x.prompt);
            } else if (x.type === 'actionRequired' && x.data?.actionType === 'toolConfirmation' && x.data.id) {
              confirmations.add(x.data.id);
              if (typeof x.data.prompt === 'string' && x.data.prompt) prompts.set(x.data.id, x.data.prompt);
            }
          }
          if (requests.length > 0 || responses.length > 0 || confirmations.size > 0) {
            const liveId = get()._streamingMessageId;
            set(st => ({
              chatMessages: st.chatMessages.map(m => {
                let calls = m.tool_calls;
                const onLive = !!liveId && m.id === liveId;
                if (msg.role === 'assistant' && onLive) {
                  for (const r of requests) {
                    // A request without an id cannot be joined to its result, and a
                    // repeated frame would add it again: the rehydrate carries it.
                    if (!r.id || (calls ?? []).some(c => c.id === r.id)) continue;
                    const { name, arguments: args } = readToolCallInner(r.toolCall);
                    calls = [...(calls ?? []), { id: r.id, name, arguments: args, live: true }];
                  }
                }
                const addedRequest = calls !== m.tool_calls;
                if (calls && onLive && confirmations.size > 0) {
                  calls = calls.map(c => (c.id && confirmations.has(c.id) && c.live && c.result === undefined && !c.awaitingApproval
                    ? { ...c, awaitingApproval: true, ...(prompts.has(c.id) ? { approvalPrompt: prompts.get(c.id) } : {}) } : c));
                }
                if (calls && responses.length > 0) {
                  calls = calls.map(c => {
                    const resp = responses.find(r => r.id && r.id === c.id);
                    if (!resp || c.result !== undefined) return c;
                    const view = readToolResult(resp.toolResult);
                    return { ...c, result: view.result, success: view.success, ...(view.images ? { images: view.images } : {}), ...(c.awaitingApproval ? { awaitingApproval: false } : {}) };
                  });
                }
                if (calls === m.tool_calls) return m;
                if (addedRequest) {
                  return { ...m, tool_calls: calls, liveNoteStart: m.liveAnswerStart ?? 0, liveAnswerStart: m.content ? m.content.length + 2 : 0 };
                }
                return { ...m, tool_calls: calls };
              }),
            }));
          }
        }

        break;
      }
      case 'Error': {
        if (isStaleTerminalFrame(data, get())) break;
        noteRequestFinished((data as { request_id?: unknown }).request_id); // an Error without one names no request
        const errMsg = (data as { type: string; error: string }).error;
        set(s => ({
          isStreaming: false,
          _streamingMessageId: null,
          _activeRequestId: null,
          _explicitStopAttempt: null,
          chatMessages: [...endLiveCalls(s.chatMessages), {
            id: `msg-${Date.now()}-err`,
            role: 'system' as const,
            content: `Error: ${errMsg}`,
            timestamp: new Date().toISOString(),
          }],
        }));
        break;
      }
      case 'Finish': {
        if (isStaleTerminalFrame(data, get())) break;
        noteRequestFinished((data as { request_id?: unknown }).request_id ?? get()._activeRequestId);
        const finishedMessageId = get()._streamingMessageId;
        const currentSessionId = get().chatSessionId;
        const stopAttempt = get()._explicitStopAttempt;
        const stopMatchesCurrentTurn = !!stopAttempt
          && stopAttempt.sessionId === currentSessionId
          && stopAttempt.requestId === get()._activeRequestId
          && stopAttempt.streamMessageId === finishedMessageId
          && stopAttempt.turnEpoch === _sessionMessagesTurnEpoch;
        const stopWasConfirmed = stopMatchesCurrentTurn && stopAttempt.cancelConfirmed === true;
        const finishReasonIsStop = (data as { reason?: string }).reason === 'stop';
        // `stop` is also the normal successful SSE finish reason. A user stop
        // requires a matching explicit cancel request confirmed by the daemon.
        const stoppedByUser = finishReasonIsStop && stopWasConfirmed;
        if (stopMatchesCurrentTurn && stopAttempt && !stopWasConfirmed) {
          // Finish and the cancel response can cross in flight. Keep the intent
          // until the POST answers, but handle this Finish as ordinary unless
          // cancellation has already been confirmed.
          set({ _explicitStopAttempt: { ...stopAttempt, finishObserved: true } });
        } else if (stopMatchesCurrentTurn) {
          set({ _explicitStopAttempt: null });
        }
        // Speak-replies (#18): voice the completed reply when enabled — after
        // the state settles, never blocking the text path.
        {
          const lastAssistant = [...get().chatMessages].reverse().find(m => m.role === 'assistant');
          // Speak ONLY a turn this client actually watched stream in.
          //
          // `connectSession` replays the WHOLE session on a null cursor (fresh
          // window, dock remount, session switch), so every historical Finish
          // arrives again — and each one used to re-synthesize the session's
          // opening reply ("Lets begin"). The content dedupe could not stop it:
          // it remembers keys, and once a later voice turn had been marked, the
          // greeting's key no longer matched. Nor could the live-conversation
          // check: the replay lands ~1.3s BEFORE the /voice socket opens, so
          // hands-free is still false (visible in daemon.err as SSE connect →
          // POST /voice/synthesize → GET /voice 101, in that order, every time).
          //
          // `isStreaming` ALONE is not enough, because it has two sources: this
          // window's own `sendMessage`, and adoption from the `ActiveRequests`
          // frame the daemon sends on every (re)connect. Popping the chat out
          // mid-turn hits the second: the new window adopts isStreaming=true,
          // THEN the null-cursor replay delivers the whole session's history,
          // and the first replayed Finish — whose `lastAssistant` is the
          // session's opening reply — passed this guard and re-spoke the
          // greeting the user had already heard.
          //
          // `_streamingMessageId` is the honest half: it is set ONLY by
          // `sendMessage` (this window's own placeholder) and deliberately left
          // alone by ActiveRequests adoption, so it is exactly "this client
          // watched this turn stream in" — which is what the rule always meant.
          // A window that merely attached to a live turn has none, and replayed
          // history never sets one, so both are silent by construction.
          const isLiveTurn = get().isStreaming && get()._streamingMessageId !== null;
          // Never during a live voice conversation (local OR mirrored from the
          // other window) either: voice turns are already spoken by the /voice
          // pipeline, so synthesizing here would double-speak.
          const voiceConversationLive =
            get().voiceEngine?.handsFree || readLiveConversation() !== null;
          const answer = lastAssistant?.content.slice(lastAssistant.liveAnswerStart ?? 0);
          if (answer && isLiveTurn && !voiceConversationLive) {
            void maybeSpeakReply(
              answer,
              undefined,
              replyDedupeKey(get().chatSessionId, answer),
            );
          }
        }
        // A turn this window only adopted keeps its hold until the fresh rows
        // arrive (see endAdoptedTurnAfterRead); an own turn ends right here.
        const adoptedTurn = !finishedMessageId && get().isStreaming;
        const finishedRequestId = get()._activeRequestId;
        if (adoptedTurn) {
          if (!stopMatchesCurrentTurn || stoppedByUser) set({ _explicitStopAttempt: null });
        } else {
          set(s => ({
            isStreaming: false,
            _streamingMessageId: null,
            _activeRequestId: null,
            ...(!stopMatchesCurrentTurn || stoppedByUser ? { _explicitStopAttempt: null } : {}),
            // No call stays live once the turn is over, even if the rehydrate below fails.
            chatMessages: endLiveCalls(
              stopMatchesCurrentTurn && finishReasonIsStop && finishedMessageId
                ? cutToWhatWasShown(s.chatMessages, finishedMessageId, s._holdShown)
                : s.chatMessages,
            ),
          }));
        }
        // Reload proposals + skills after each reply completes — the agent may
        // have created a skill (save_skill) or a new proposal may have fired.
        get().loadProposals();
        get().loadSkills();
        // Rehydrate the conversation from the daemon now the turn is done: it's
        // the authoritative copy, and only IT carries the tool requests joined
        // to their responses (indexToolResponses, #658). So tool cards light up
        // with real names + typed results the moment the turn finishes — no
        // manual reopen. Runs AFTER streaming ends (isStreaming already false),
        // so it never races the streaming text path. (True mid-turn live tool
        // render needs UpdateConversation reconciliation against the client
        // streaming message — a separate, behaviorally-verified follow-on.)
        {
          const sid = get().chatSessionId;
          if (sid && adoptedTurn) endAdoptedTurnAfterRead(get, set, sid, finishedRequestId);
          else if (sid) void get().loadSessionMessages(sid, { retainMessageId: finishedMessageId });
        }
        break;
      }
      case 'ContextAttached': {
        // Associate probed/recalled memories with the currently streaming message
        const ctx = data as { type: string; probed_memories: ProbedMemoryRef[]; recalled_memories: RecalledMemoryRef[] };
        const streamId = get()._streamingMessageId;
        if (streamId) {
          set(s => ({
            chatMessages: s.chatMessages.map(m =>
              m.id === streamId ? { ...m, context_attached: { probed_memories: ctx.probed_memories, recalled_memories: ctx.recalled_memories } } : m
            ),
          }));
        } else {
          // Store pending context for the next assistant message
          set({ _pendingContext: { probed_memories: ctx.probed_memories, recalled_memories: ctx.recalled_memories } });
        }
        break;
      }
    }
  },

  // Project navigation (from agent/voice)
  pendingProjectNavigation: null,
  setPendingProjectNavigation: (id) => set({ pendingProjectNavigation: id }),

  pendingPersonNavigation: null,
  setPendingPersonNavigation: (pending) => set({ pendingPersonNavigation: pending }),

  // Brain-loop "View in Brain" deep-link. Stash the target, then switch to the
  // Brain workspace; BrainView consumes pendingBrainMemory on mount/refresh, so
  // the focus still resolves if the Brain view was not yet open (mirrors the
  // pendingBrowserUrl / pendingTerminalLaunch seams).
  pendingBrainMemory: null,
  focusBrainMemory: (target) => {
    set({ pendingBrainMemory: target });
    navigateToTool('memory');
  },
  clearPendingBrainMemory: () => set({ pendingBrainMemory: null }),

  pendingSettingsSection: null,
  setPendingSettingsSection: (section) => set({ pendingSettingsSection: section }),

  pendingAgentFocus: null,
  openAgentSettings: (id) => {
    set({
      pendingAgentFocus: id,
      pendingSettingsSection: 'agents',
      activePanel: 'settings',
    });
  },
  clearPendingAgentFocus: () => set({ pendingAgentFocus: null }),

  pendingWorldAgent: null,
  focusWorldAgent: (id) => {
    // Only arm the pending focus if the World view is actually reachable —
    // otherwise it would sit in the store and yank a later, unrelated visit.
    if (!navigateToTool('world')) return false;
    set({ pendingWorldAgent: id });
    return true;
  },
  clearPendingWorldAgent: () => set({ pendingWorldAgent: null }),

  pendingDecisionInbox: false,
  openDecisionInbox: () => {
    // Same rule as focusWorldAgent: only arm the pending open if the
    // destination is actually reachable, or the flag sits in the store and
    // yanks a later, unrelated visit to Home.
    if (!navigateToTool('dashboard')) return false;
    set({ pendingDecisionInbox: true });
    return true;
  },
  clearPendingDecisionInbox: () => set({ pendingDecisionInbox: false }),

  pendingTerminalLaunch: null,
  setPendingTerminalLaunch: (launch) => set({
    pendingTerminalLaunch: launch
      ? { ...launch, id: launch.id ?? `launch-${Date.now()}-${++launchSeq}` }
      : null,
  }),

  // Harness model switching, moved out of TerminalManager so the statusline
  // picker and the (detached-only) terminal picker share one selection.
  harnessModelSessionId: null,
  harnessModelSelections: {},
  harnessModelRequest: null,
  setHarnessModelSession: (sessionId) => {
    if (get().harnessModelSessionId === sessionId) return;
    // A request belongs to the session it was written to. Switching tabs must
    // not leave "requested x/y" hanging over a terminal that never got it.
    set({ harnessModelSessionId: sessionId, harnessModelRequest: null });
  },
  requestHarnessModel: async ({ provider, model }) => {
    const sessionId = get().harnessModelSessionId;
    // No live harness means no PTY to write to. The surfaces already refuse to
    // offer the control in that state; this is the second lock on the door.
    if (!sessionId) return;
    if (harnessModelTimer) { clearTimeout(harnessModelTimer); harnessModelTimer = null; }
    set({ harnessModelRequest: { sessionId, provider, model } });
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      await invoke('write_to_pty', { sessionId, data: `/model ${provider}/${model}\r` });
      // Writing to the PTY only proves delivery. The CLI validates the route
      // and prints the authoritative result, so this stays a request and the
      // picker does not falsely mark the model active.
      harnessModelTimer = setTimeout(() => {
        harnessModelTimer = null;
        if (get().harnessModelRequest?.sessionId === sessionId) set({ harnessModelRequest: null });
      }, HARNESS_MODEL_REQUEST_TIMEOUT_MS);
    } catch (err) {
      // The CLI owns success/error rendering. A failed write is intentionally
      // quiet here so the UI never claims that the model changed.
      if (get().harnessModelRequest?.sessionId === sessionId) set({ harnessModelRequest: null });
      console.error('[terminal] model switch injection failed:', err);
    }
  },
  confirmHarnessModel: (sessionId, value) => {
    if (harnessModelTimer) { clearTimeout(harnessModelTimer); harnessModelTimer = null; }
    set(s => ({
      harnessModelSelections: { ...s.harnessModelSelections, [sessionId]: value },
      harnessModelRequest: s.harnessModelRequest?.sessionId === sessionId
        ? null : s.harnessModelRequest,
    }));
  },
  openGrowLens: null,
  setOpenGrowLens: (lens) => set({ openGrowLens: lens }),

  // In-app browser navigation: focus Build and ensure its Browser pane is
  // visible before queuing the URL. Agent requests also carry their server
  // deadline/request id so a delayed mount cannot replay an expired tab.
  pendingBrowserUrl: null,
  pendingBrowserNavigationRequestId: null,
  pendingBrowserNavigationDeadlineUnixMs: null,
  openGrowForProject: null,
  growProject: (projectId) => { set({ openGrowForProject: projectId }); navigateToTool('grow'); },
  setOpenGrowForProject: (id) => set({ openGrowForProject: id }),
  pendingCardNavigation: null,
  openCardOnBoard: (projectId, cardId) => {
    // Reuse pendingProjectNavigation for the project hop rather than selecting
    // the project here: that path already self-heals when the target is missing
    // from ProjectsView's ≤5s-old snapshot (#266). pendingCardNavigation adds
    // only what it doesn't cover — open the Kanban lens, highlight the card.
    set({
      pendingProjectNavigation: projectId,
      pendingCardNavigation: { projectId, cardId },
    });
    navigateToTool('projects');
  },
  clearPendingCardNavigation: () => set({ pendingCardNavigation: null }),
  pendingNoteNavigation: null,
  activeMeeting: null,
  openMeeting: (meetingId, noteId, title) => set({ activeMeeting: { meetingId, noteId: noteId ?? null, title: title ?? null }, activePanel: 'meetings' }),
  closeMeeting: () => set({ activeMeeting: null }),
  focusProjectNote: (projectId, noteId) => {
    set({
      pendingProjectNavigation: projectId,
      pendingNoteNavigation: { projectId, noteId },
    });
    navigateToTool('projects');
  },
  clearPendingNoteNavigation: () => set({ pendingNoteNavigation: null }),
  buildTerminalHidden: false,
  buildBrowserHidden: false,
  // Never allow both hidden: hiding one re-shows the other.
  toggleBuildTerminal: () =>
    set(s => ({
      buildTerminalHidden: !s.buildTerminalHidden,
      buildBrowserHidden: s.buildTerminalHidden ? s.buildBrowserHidden : false,
    })),
  toggleBuildBrowser: () =>
    set(s => ({
      buildBrowserHidden: !s.buildBrowserHidden,
      buildTerminalHidden: s.buildBrowserHidden ? s.buildTerminalHidden : false,
    })),
  openInBrowser: (url, requestId, deadlineUnixMs) => {
    // Do not leave a queued URL behind when this layout cannot open Build —
    // a later, unrelated Build visit must not inherit a stale deep link.
    if (!navigateToTool('build')) return false;
    set({
      buildBrowserHidden: false,
      pendingBrowserUrl: url,
      pendingBrowserNavigationRequestId: requestId ?? null,
      pendingBrowserNavigationDeadlineUnixMs: requestId ? (deadlineUnixMs ?? null) : null,
    });
    return true;
  },
  clearPendingBrowserUrl: (requestId) => set((s) => {
    if ((requestId ?? null) !== s.pendingBrowserNavigationRequestId) return {};
    return {
      pendingBrowserUrl: null,
      pendingBrowserNavigationRequestId: null,
      pendingBrowserNavigationDeadlineUnixMs: null,
    };
  }),

  // Browser overlay z-order
  overlayBlockingBrowser: 0,
  pushBrowserOverlay: () => set(s => ({ overlayBlockingBrowser: s.overlayBlockingBrowser + 1 })),
  popBrowserOverlay: () => set(s => ({ overlayBlockingBrowser: Math.max(0, s.overlayBlockingBrowser - 1) })),
  dismissInAppBrowser: () =>
    set(s => ({
      overlayBlockingBrowser: 0,
      pendingBrowserUrl: null,
      pendingBrowserNavigationRequestId: null,
      pendingBrowserNavigationDeadlineUnixMs: null,
      buildBrowserHidden: true,
      buildTerminalHidden: s.buildTerminalHidden && !s.buildBrowserHidden ? false : s.buildTerminalHidden,
    })),

  // Browser pane rect, published for the sidebar tooltip (2026-09-01)
  browserPaneRect: null,
  setBrowserPaneRect: (rect) => set(s => {
    // Identity matters: written on every bounds sync (every resize, every
    // tab switch). Re-setting an equal rect would re-render every consumer
    // (the tooltip, if one happens to be up) for no change.
    const prev = s.browserPaneRect;
    if (prev === rect) return {};
    if (prev && rect && prev.x === rect.x && prev.y === rect.y
        && prev.width === rect.width && prev.height === rect.height) return {};
    return { browserPaneRect: rect };
  }),

  // Collapsed chat launcher corner reservation (#553)
  chatLauncherSize: null,
  chatDockOpen: false,
  // Never open the dock while chat is DETACHED: the two are meant to be
  // mutually exclusive, but ~10 call sites (activity cards, session switch,
  // navigate_app, LearnNext…) called this blindly, producing two live chat
  // surfaces — and, mid-conversation, two orbs in two windows. Focus the
  // detached window instead, which is what the user actually wants.
  openChatDock: () => {
    if (get().chatWindowOpen) {
      void (async () => {
        try {
          const { WebviewWindow } = await import('@tauri-apps/api/webviewWindow');
          const existing = await WebviewWindow.getByLabel('chat');
          if (existing) { await existing.show(); await existing.setFocus(); return; }
        } catch { /* not Tauri or window gone — fall through to the dock */ }
        set({ chatWindowOpen: false, chatDockOpen: true });
      })();
      return;
    }
    set({ chatDockOpen: true });
  },
  closeChatDock: () => set({ chatDockOpen: false }),
  chatWindowOpen: false,
  setChatWindowOpen: (open) => set({ chatWindowOpen: open }),
  voiceConversation: null,
  setVoiceConversation: (conv) => set({ voiceConversation: conv }),
  worldConversationActive: false,
  setWorldConversationActive: (active) => set({ worldConversationActive: active }),
  voicePresence: INITIAL_PRESENCE,
  dispatchVoicePresence: (event) => set(st => {
    const next = presenceReducer(st.voicePresence, event);
    return next === st.voicePresence ? st : { voicePresence: next };
  }),
  voiceEngine: null,
  setVoiceEngine: (engine) => set({ voiceEngine: engine }),
  setChatLauncherSize: (size) => set(s => {
    const prev = s.chatLauncherSize;
    if (prev === size) return s;
    if (prev && size && prev.width === size.width && prev.height === size.height && prev.bottomInset === size.bottomInset) return s;
    return { chatLauncherSize: size };
  }),

  // ── Per-session SSE (replaces WebSocket) ──
  _eventSource: null,
  _reconnectTimer: null,
  _reconnectAttempts: 0,
  _lastEventId: null,
  _lastEventSessionId: null,
  chatActiveKnown: false,
  _holdOutageReleased: false,
  _holdAttachPending: false,
  _holdShown: {},
  chatSessionUpdatedAt: null,

  connectSession: async (sessionId: string) => {
    streamBuffer.flush();
    _lastFrameAt = Date.now();
    const epoch = ++_sseConnectEpoch;
    const state = get();
    // Close existing connection
    if (state._eventSource) {
      state._eventSource.close();
    }
    if (state._reconnectTimer) {
      clearTimeout(state._reconnectTimer);
    }

    // The SSE cursor is per-session (sequence numbers restart on every bus):
    // reset it when this connection targets a different session than the one
    // the cursor was recorded against.
    if (state._lastEventSessionId !== sessionId) {
      set({ _lastEventId: null, _lastEventSessionId: sessionId, chatActiveKnown: false });
    }

    set({ connectionStatus: 'connecting' });
    startEventPruning();

    // Resume the replay after the last event we processed (P1): EventSource
    // can't set the Last-Event-ID header on this manual reconnect, so the
    // cursor rides a query param. First connect (null cursor) replays all.
    // The daemon token rides the query too (C1/C2 auth) — awaiting it opens
    // an async gap, so re-check the epoch before constructing the stream.
    const url = await api.sessionEventsUrl(sessionId, get()._lastEventId);
    if (epoch !== _sseConnectEpoch) return; // superseded while awaiting the token
    const es = new EventSource(url);

    es.onopen = () => {
      if (epoch !== _sseConnectEpoch || get().chatSessionId !== sessionId) return;
      set({ connectionStatus: 'connected', _reconnectAttempts: 0 });
      get().loadSkills();
      get().loadProposals();
      if (get().workspacesLoaded && !get().workspacesError) {
        void get().refreshWorkspaces();
      } else {
        void get().loadWorkspaces();
      }
    };

    es.onmessage = (ev) => {
      if (epoch !== _sseConnectEpoch || get().chatSessionId !== sessionId) return;
      try {
        get().handleSessionEvent(JSON.parse(ev.data) as SSEEvent, ev.lastEventId ?? '');
      } catch {
        // Skip malformed events on reconnect as well.
        if (ev.lastEventId && epoch === _sseConnectEpoch && get().chatSessionId === sessionId) {
          set({ _lastEventId: ev.lastEventId });
        }
      }
    };

    es.onerror = () => {
      if (epoch !== _sseConnectEpoch || get().chatSessionId !== sessionId) return;
      // Ignore callbacks queued by the closed source during the backoff.
      _sseConnectEpoch++;
      streamBuffer.flush();
      es.close();
      set({ connectionStatus: 'disconnected', _eventSource: null });
      const attempts = get()._reconnectAttempts;
      const delay = Math.min(RECONNECT_BASE_MS * Math.pow(2, attempts), RECONNECT_MAX_MS);
      set({ _reconnectAttempts: attempts + 1 });
      const timer = setTimeout(() => {
        const sid = get().chatSessionId;
        if (sid) get().connectSession(sid);
      }, delay);
      set({ _reconnectTimer: timer });
    };

    set({ _eventSource: es });
  },

  disconnectSession: () => {
    streamBuffer.flush();
    _sseConnectEpoch++; // cancel any connect still awaiting the daemon token
    const { _eventSource, _reconnectTimer } = get();
    if (_reconnectTimer) clearTimeout(_reconnectTimer);
    if (_eventSource) _eventSource.close();
    set({
      chatActiveKnown: false, _holdAttachPending: false,
      _eventSource: null, _reconnectTimer: null,
      connectionStatus: 'disconnected', _reconnectAttempts: 0,
    });
  },
}));

// One chat stream per window. A delayed flush must never land in a replacement turn.
const streamBuffer = createHiddenStream(appendStreamDelta);

function appendStreamDelta(sessionId: string | null, streamMsgId: string, delta: string, thinkingDelta: string) {
  const state = useCommandCenter.getState();
  if (state.chatSessionId !== sessionId || state._streamingMessageId !== streamMsgId) return;
  const pending = state._pendingContext;
  const textBrk = state._textBreakPending && !!delta;
  const thinkBrk = state._thinkingBreakPending && !!thinkingDelta;
  // The live row usually ends the list. A later notice can follow it.
  // Copy the array once without invoking a callback for every prior turn.
  let index = state.chatMessages.length - 1;
  while (index >= 0 && state.chatMessages[index].id !== streamMsgId) index--;
  if (index < 0) return;
  const m = state.chatMessages[index];
  const chatMessages = state.chatMessages.slice();
  chatMessages[index] = {
    ...m,
    content: m.content + (textBrk && m.content ? '\n\n' : '') + delta,
    ...(thinkingDelta
      ? { thinking: (m.thinking ?? '') + (thinkBrk && m.thinking ? '\n\n' : '') + thinkingDelta }
      : {}),
    ...(pending && !m.context_attached ? { context_attached: pending } : {}),
  };
  useCommandCenter.setState({
    _pendingContext: null,
    // Each channel consumes its own break only when it appends.
    ...(delta ? { _textBreakPending: false } : {}),
    ...(thinkingDelta ? { _thinkingBreakPending: false } : {}),
    chatMessages,
  });
}

// Mirror the api layer's auth state into the store so the UI can show it. The
// token load starts at api-module import, which is before this store exists,
// so the initial value is read above and only changes arrive here.
onDaemonTokenError(message => {
  useCommandCenter.setState({ daemonAuthError: message });
});
