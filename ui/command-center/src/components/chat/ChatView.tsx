import { useEffect, useRef, useState } from 'react';
import { useVoiceSurface } from '../../lib/voiceSurfaces';
import { useLiveSessionSync } from '../../lib/liveSessionSync';
import { useCommandCenter } from '../../lib/store';
import { api } from '../../lib/api';
import { MessageList } from './MessageList';
import { ChatInput } from './ChatInput';
import type { ChatInputHandle } from './ChatInput';
import { SkillPromptBanner } from './SkillPromptBanner';
import { RoleRoutingPrompt } from './RoleRoutingPrompt';
import { ModelPicker } from './ModelPicker';
import { SessionPicker } from './SessionPicker';
import { VoiceOrb } from '../voice/VoiceOrb';
import { DiscussNotice } from './DiscussNotice';
import { DropZone } from './DropZone';
import { ChatSetupCard } from './ChatSetupCard';
import { chatSetupState, modelSetupReadiness } from './chatSetupState';
import { OnGlassContext } from '../../styles/onGlass';
import { SolidPlane } from '../common/SolidPlane';
import { space, textSize } from '../../styles/tokens';

export function ChatView() {
  // The composer's mic and the conversation orb live here, so this is a voice
  // surface while it has a real box on screen (dock, workspace panel).
  const viewRef = useRef<HTMLDivElement>(null);
  useVoiceSurface(viewRef);
  const attachmentStatus = useCommandCenter(s => s.attachmentStatus);
  const loadSessionMessages = useCommandCenter(s => s.loadSessionMessages);
  const ensureSession = useCommandCenter(s => s.ensureSession);
  const connectSession = useCommandCenter(s => s.connectSession);
  const setAgentName = useCommandCenter(s => s.setAgentName);
  const providers = useCommandCenter(s => s.providers);
  const providersError = useCommandCenter(s => s.providersError);
  const chatResolvedRoute = useCommandCenter(s => s.chatResolvedRoute);
  const chatSessionRouteEvidence = useCommandCenter(s => s.chatSessionRouteEvidence);
  const loadProviders = useCommandCenter(s => s.loadProviders);
  const configRev = useCommandCenter(s => s.configRev);
  const messageCount = useCommandCenter(s => s.chatMessages?.length ?? 0);
  const chatHistoryLoaded = useCommandCenter(s => s.chatHistoryLoaded);
  const isStreaming = useCommandCenter(s => s.isStreaming);
  const sessionLoadError = useCommandCenter(s => s.sessionLoadError);
  const daemonAuthError = useCommandCenter(s => s.daemonAuthError);
  const [providerCheckKnown, setProviderCheckKnown] = useState(false);
  useEffect(() => {
    let active = true;
    setProviderCheckKnown(false);
    void loadProviders().then(() => { if (active) setProviderCheckKnown(true); });
    return () => { active = false; };
  }, [loadProviders, configRev]);
  useLiveSessionSync();
  const chatInputRef = useRef<ChatInputHandle>(null);
  // #629 multi-client liveness: re-read identity when `identity_changed`
  // arrives on /events (persona edited on another device).
  const identityRev = useCommandCenter(s => s.identityRev);
  // Files dropped on the app shell while the dock is the chat surface land in
  // this composer (see App.handleDrop). Subscribing to the field (not just
  // takeChatFiles) makes a drop that happens after mount consume too.
  const pendingChatFiles = useCommandCenter(s => s.pendingChatFiles);
  useEffect(() => {
    if (!pendingChatFiles) return;
    const files = useCommandCenter.getState().takeChatFiles();
    if (files && files.length > 0) chatInputRef.current?.addFiles(files);
  }, [pendingChatFiles]);

  useEffect(() => {
    api.getIdentity().then(id => setAgentName(id.first_name)).catch(() => {});
  }, [identityRev]); // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => {
    let disposed = false;
    const selectionEpoch = useCommandCenter.getState().getChatSessionSelectionEpoch();
    const stillOwnsMountSelection = () => !disposed
      && useCommandCenter.getState().getChatSessionSelectionEpoch() === selectionEpoch;
    (async () => {
      const sessionId = await ensureSession();
      if (sessionId && stillOwnsMountSelection() && useCommandCenter.getState().chatSessionId === sessionId) {
        await loadSessionMessages(sessionId);
        if (stillOwnsMountSelection() && useCommandCenter.getState().chatSessionId === sessionId) void connectSession(sessionId);
      }
    })();

    return () => {
      disposed = true;
      useCommandCenter.getState().disconnectSession();
    };
  }, []); // eslint-disable-line react-hooks/exhaustive-deps

  // Conversation mode (hands-free voice): the orb takes over the whole chat
  // surface. Published by VoiceButton, which keeps running underneath — the
  // overlay is visual only, turn-taking stays with the VAD.
  const voiceConversation = useCommandCenter(s => s.voiceConversation);
  const worldConversationActive = useCommandCenter(s => s.worldConversationActive);
  // With chat detached, THAT window's mirror orb is the conversation surface.
  // Without this guard the dock rendered a second orb simultaneously.
  const chatWindowOpen = useCommandCenter(s => s.chatWindowOpen);
  const voiceOverlay = Boolean(voiceConversation && !chatWindowOpen && !worldConversationActive);
  const modelReadiness = modelSetupReadiness({
    providers: providers ?? [], providerCheckKnown, providersError: !!providersError,
    chatRoute: chatResolvedRoute, sessionRouteEvidence: chatSessionRouteEvidence,
    hasConversation: messageCount > 0,
  });
  const setupState = chatSetupState({
    modelReadiness, historyLoaded: !!chatHistoryLoaded,
    messageCount, streaming: !!isStreaming,
    sessionLoadError: sessionLoadError ?? null, daemonAuthError: daemonAuthError ?? null,
    voiceActive: !!voiceConversation,
  });

  return (
    <DropZone zoneId="chat-dock-drop" priority={20} onDrop={(files) => chatInputRef.current?.addFiles(files)}>
      <OnGlassContext.Provider value>
      <div ref={viewRef} className="pa-chat-view relative flex h-full min-h-0 flex-col">
      <div
        className="pa-chat-pickers flex flex-wrap items-center justify-between gap-2 px-4 py-2.5"
      >
        {/* Keep this row unclipped: SessionPicker's panel opens below it. */}
        <SessionPicker />
        <ModelPicker />
      </div>

      {/* The transcript is a READING area: a SolidPlane inside the glass frame
          (the field shows around it in the main window). */}
      <SolidPlane className="pa-chat-transcript" style={{ flex: 1, minHeight: 0 }}>
      {setupState ? <ChatSetupCard state={setupState} onRetry={() => {
        setProviderCheckKnown(false);
        void loadProviders().then(() => setProviderCheckKnown(true));
      }} /> : <MessageList />}
      </SolidPlane>
      {/* Meeting-recorder dock slot: MeetingRecorder portals its live panel
          here while the dock is open (state stays in the Sidebar mount). Its
          own row, never shrunk and never capped: the panel needs about 400px
          and the message list above gives up the room. */}
      <div id="meeting-dock-slot" data-testid="meeting-dock-slot" style={{ flex: '0 0 auto' }} />
      <div data-testid="chat-notice-rail" style={{ flexShrink: 1, minHeight: 0, maxHeight: '35vh', overflowY: 'auto' }}>
        <SkillPromptBanner />
        <RoleRoutingPrompt />
        <DiscussNotice />
      </div>
      {/* Pending decisions are NOT shown here. They were a strip of cards
          above the composer (and a footer inside the voice orb) carrying
          Approve / Reject / Add note / Discuss buttons; the user asked for
          them out of chat on 2026-09-20. The Decision Inbox on Home is where
          they live, and Henry still raises them in conversation. */}
      {attachmentStatus && (
        <div role="status" aria-live="polite" data-testid="chat-attachment-status"
          style={{ flexShrink: 0, padding: `${space.xs}px ${space.xxl}px`, fontSize: textSize.micro, opacity: 0.75 }}>
          {attachmentStatus}
        </div>
      )}
      <div data-testid="chat-composer-slot" style={{ flexShrink: 0 }}>
        <ChatInput ref={chatInputRef} modelReadiness={modelReadiness} />
      </div>

      {/* The decisions go INSIDE the orb, not over it. They used to be a second
          absolutely-positioned layer (`bottom: space.huge`, `zIndex: 70`) above
          the orb's own `inset: 0` takeover: nothing tied the two boxes
          together, and the orb centres its state labels in the full surface
          height, so `SAY "Hey Henry"` and `click anywhere to end the
          conversation` rendered straight through the decision cards' text
          (reported 2026-09-18). As the orb's footer they are flex siblings of
          the orb block, so the orb gives up the height they take. */}
      {voiceConversation && voiceOverlay && (
        <VoiceOrb
          state={voiceConversation.state}
          getPlaybackAnalyser={voiceConversation.getPlaybackAnalyser}
          getMicAnalyser={voiceConversation.getMicAnalyser}
          onExit={voiceConversation.exit}
          wakeHint={voiceConversation.wakeHint}
        />
      )}
      </div>
      </OnGlassContext.Provider>
    </DropZone>
  );
}
