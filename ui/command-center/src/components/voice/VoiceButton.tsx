/**
 * VoiceButton — push-to-talk mic button for the chat input row.
 *
 * Triggers: hold button OR hold spacebar (when text input is not focused).
 * Connection: persistent socket, auto-connects on first use.
 * State: idle → click to activate → ready → hold to talk → recording → processing → playing → ready.
 */
import { useEffect, useRef, useCallback, type CSSProperties } from 'react';
import { FiMic } from 'react-icons/fi';
import { VoiceState, isInterruptibleState } from '../../hooks/useVoice';
import { useCommandCenter } from '../../lib/store';
import { useChatVoice } from '../../lib/useChatVoice';
import {
  requestVoiceEnd,
  requestVoiceInterrupt,
  requestVoiceStart,
} from '../../lib/voiceHandoff';

/** True inside the popped-out chat WebviewWindow (index.html?view=chat). */
const isChatWindow =
  typeof location !== 'undefined' &&
  new URLSearchParams(location.search).get('view') === 'chat';
import { useTheme } from '../../styles/useTheme';
import type { ThemeColors } from '../../styles/useTheme';
import { VoiceVisualizer } from './VoiceVisualizer';
import { handsFreeStatusLabel, voiceStateLabel } from './voiceStatus';
import { radius, space, alpha, textSize } from '../../styles/tokens';
import { Button } from '../common/Button';
import { Tooltip } from '../common/Tooltip';

/** The mic and its sibling chip are toolbar-dense controls, not prominent
 *  ones, so they stay rounded rectangles rather than capsules (D5).
 *
 *  The composer's only home for this button, so it takes the composer's
 *  control size: attach, mic, field and send now share one height and one
 *  radius (QA 2026-09-20 — "the send message button ... needs design work";
 *  three sizes in one row was half of why). */
const CONTROL = 36;

/**
 * The composer mic is voice push-to-talk with the agent, NOT dictation into the
 * message box (owner report, 2026-11-25: it "did nothing" as a dictation mic).
 * The idle and ready tooltips say so; the busy states keep their short labels.
 */
export function micTooltip(state: VoiceState, agentName: string): string {
  if (state === 'idle') return `Voice chat with ${agentName}, not dictation into the box. Click to turn on (spacebar to talk)`;
  if (state === 'ready') return `Hold to talk to ${agentName} (spacebar). Voice chat: your words are not typed into the box`;
  if (isInterruptibleState(state)) return `Click or press Space to interrupt ${agentName}`;
  return voiceStateLabel(state);
}

function stateColorMap(colors: ThemeColors): Record<VoiceState, string> {
  return {
    idle: colors.textDim,
    connecting: colors.warning,
    ready: colors.cyan,
    recording: colors.danger,
    processing: colors.warning,
    playing: colors.success,
    error: colors.danger,
  };
}

// Space belongs to the focused control, including custom keyboard widgets.
// The mic itself is the exception. Holding Space there is push-to-talk.
function canUseSpace(e: KeyboardEvent, mic: HTMLButtonElement | null) {
  if (e.defaultPrevented || e.isComposing || e.keyCode === 229 || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return false;
  const el = e.target instanceof Element && e.target !== document.body ? e.target : document.activeElement;
  if (el === mic) return true;
  return !el?.closest('button,input,textarea,select,a[href],summary,[contenteditable],[role],[tabindex],dialog');
}

export function VoiceButton() {
  const { colors } = useTheme();
  // Pure view over the MAIN window's VoiceHost engine (store slice). In the
  // popped-out chat window there is no local engine — this becomes a remote
  // control: it reads the polled live feed and sends start/end commands, so
  // one conversation runs in one place no matter which surface drives it.
  const engine = useCommandCenter(s => s.voiceEngine);
  const agentName = useCommandCenter(s => s.agentName);
  const remoteState = useChatVoice(live => live?.state ?? null, isChatWindow);
  const state = (engine?.state ?? remoteState ?? 'idle') as VoiceState;
  const error = engine?.error ?? null;
  const handsFree = engine?.handsFree ?? (remoteState !== null);
  const gatedWakePhrase =
    engine?.wakeWord.active && engine.wakeWord.gated
      ? engine.wakeWord.phrase
      : null;
  const noop = () => {};
  const activate = engine?.activate ?? (isChatWindow ? requestVoiceStart : noop);
  const deactivate = engine?.deactivate ?? (isChatWindow ? requestVoiceEnd : noop);
  const startRecording = engine?.startRecording ?? noop;
  const stopRecording = engine?.stopRecording ?? noop;
  const interrupt = engine?.interrupt ?? (isChatWindow ? requestVoiceInterrupt : noop);
  const getAnalyser = engine?.getAnalyser ?? (() => null);
  // The mirror sends a single End command. The owner releases its mic.
  const setHandsFree = engine?.setHandsFree ?? noop;

  const mic = useRef<HTMLButtonElement>(null);
  const hold = useRef<'key' | 'pointer' | null>(null);
  const stop = useRef(stopRecording);
  stop.current = stopRecording;
  const release = useCallback(() => {
    if (hold.current === null) return;
    hold.current = null;
    stop.current();
  }, []);

  // Releases must survive a quick tap (before the recording render), pointer
  // cancellation, tab changes and losing focus while the key is still down.
  useEffect(() => {
    const up = (e: KeyboardEvent) => {
      if (e.code === 'Space' && hold.current === 'key') { e.preventDefault(); release(); }
    };
    const hidden = () => { if (document.hidden) release(); };
    window.addEventListener('keyup', up);
    window.addEventListener('blur', release);
    document.addEventListener('visibilitychange', hidden);
    return () => {
      window.removeEventListener('keyup', up);
      window.removeEventListener('blur', release);
      document.removeEventListener('visibilitychange', hidden);
      release();
    };
  }, [release]);

  useEffect(() => {
    const down = (e: KeyboardEvent) => {
      if (e.code !== 'Space' || e.repeat || hold.current || !canUseSpace(e, mic.current)) return;
      if (isInterruptibleState(state)) {
        e.preventDefault();
        interrupt();
      } else if (state === 'ready' && engine && !handsFree) {
        e.preventDefault();
        hold.current = 'key';
        startRecording();
      }
    };
    window.addEventListener('keydown', down);
    return () => window.removeEventListener('keydown', down);
  }, [state, engine, handsFree, startRecording, interrupt]);

  // --- Button handlers ---
  const suppressClick = useRef(false);
  const handleClick = useCallback((e: React.MouseEvent<HTMLButtonElement>) => {
    // Releasing the mic creates a click. It must never interrupt the reply.
    if (e.detail > 0 && suppressClick.current) { suppressClick.current = false; return; }
    if (handsFree) {
      // In hands-free the mic button is the OFF switch, whatever the state —
      // previously a click during 'recording' did nothing and a click during
      // playing only interrupted, so there was no way to stop it listening.
      // Leave hands-free AND fully deactivate (release mic + socket).
      void setHandsFree(false);
      deactivate();
    } else if (state === 'idle' || state === 'error') {
      activate();
    } else if (isInterruptibleState(state)) {
      // Barge-in (#398): the mic button doubles as a Stop button while Henry is
      // thinking/speaking — click halts the reply and returns to listening.
      interrupt();
    } else if (state === 'ready' || state === 'connecting') {
      deactivate();
    }
  }, [handsFree, state, activate, deactivate, interrupt, setHandsFree]);

  const handlePointerDown = (event: React.PointerEvent<HTMLButtonElement>) => {
    if (handsFree || !engine || hold.current || event.button !== 0) return;
    hold.current = 'pointer';
    startRecording();
  };
  const handlePointerUp = () => {
    suppressClick.current = hold.current === 'pointer';
    if (suppressClick.current) release();
  };

  const isActive = state !== 'idle';
  const stateColor = stateColorMap(colors)[state];
  const showLabel = state === 'recording' || state === 'processing' || state === 'connecting';

  const isBusy = state === 'processing' || state === 'playing';
  // The mic's four resting faces, unchanged — now expressed as `.pa-btn` custom
  // properties so the state that was only reachable through a pair of mouse
  // handlers (the muted glyph coming up to full while idle) is CSS, and the
  // press give arrives with it. `bgHover`/`borderHover` deliberately repeat the
  // resting values: this control already signals its state through its fill, so
  // a hover fill on top of "recording" would be a second, competing signal.
  const face =
    state === 'recording'
      ? { bg: alpha(colors.danger, 0.2), fg: colors.danger, border: colors.danger, fgHover: colors.danger }
      : isBusy
        ? { bg: colors.fillSubtle, fg: colors.textMuted, border: colors.border, fgHover: colors.textMuted }
        : isActive
          ? { bg: colors.cyanSoft, fg: colors.cyan, border: alpha(colors.cyan, 0.502), fgHover: colors.cyan }
          : { bg: colors.fillSubtle, fg: colors.textMuted, border: colors.border, fgHover: colors.text };

  const micTip = handsFree ? 'End voice chat' : state === 'connecting' ? 'Cancel voice connection'
    : state === 'error' ? 'Retry voice chat' : !engine && !isChatWindow ? 'Voice is waiting for a chat session'
    : isChatWindow ? 'Start hands-free voice chat' : micTooltip(state, agentName);

  return (
    <div style={{ display: 'flex', alignItems: 'center', gap: space.xs }}>
      <Tooltip content={micTip}>
        <Button size="legacy"
          colors={colors}
          variant="bare"
          ref={mic}
          type="button"
          disabled={!engine && !isChatWindow}
          onClick={handleClick}
          onPointerDown={state === 'ready' ? handlePointerDown : undefined}
          onPointerUp={handlePointerUp}
          onPointerCancel={handlePointerUp}
          onPointerLeave={handlePointerUp}
          aria-label={state === 'idle' && !handsFree && !isChatWindow ? 'Voice' : micTip}
          style={{
            '--pa-btn-bg': face.bg,
            '--pa-btn-fg': face.fg,
            '--pa-btn-border': face.border,
            '--pa-btn-bg-hover': face.bg,
            '--pa-btn-border-hover': face.border,
            '--pa-btn-fg-hover': face.fgHover,
            '--pa-btn-bg-active': face.bg,
            '--pa-btn-pad': '0',
            '--pa-btn-radius': `${radius.md}px`,
            width: CONTROL,
            height: CONTROL,
            flexShrink: 0,
          } as CSSProperties}
        >
          <FiMic
            size={12}
            color={isActive ? stateColor : 'currentColor'}
            style={{ display: 'block' }}
          />
        </Button>
      </Tooltip>

      {/* While the agent speaks, the waveform IS the label — a live frequency
          visualization instead of static "Speaking..." text. Clicking it
          enters HANDS-FREE (#19): the mic stays open, turns are taken by
          voice-activity detection (silence ends your turn, loud speech barges
          in), no spacebar needed. Click again to leave. */}
      {handsFree ? (
        <Tooltip content="End voice chat">
          <Button size="legacy"
            colors={colors}
            aria-label="End voice chat"
            onClick={() => {
              void setHandsFree(false);
              deactivate();
            }}
            style={{
              '--pa-btn-bg': colors.cyanSoft,
              '--pa-btn-fg': 'inherit',
              '--pa-btn-border': alpha(colors.cyan, 0.502),
              '--pa-btn-bg-hover': colors.cyanSoft,
              '--pa-btn-border-hover': colors.cyan,
              '--pa-btn-bg-active': colors.cyanSoft,
              '--pa-btn-pad': `${space.xs}px ${space.md}px`,
              '--pa-btn-radius': `${radius.sm}px`,
              gap: space.sm,
            } as CSSProperties}
          >
            {state === 'playing' && engine ? (
              <VoiceVisualizer getAnalyser={getAnalyser} active />
            ) : (
              <span style={{ fontSize: textSize.micro, color: colors.accentText, whiteSpace: engine?.wakeWord.notice ? 'normal' : 'nowrap' }}>
                {state === 'ready' && engine?.wakeWord.notice
                  ? engine.wakeWord.notice
                  : handsFreeStatusLabel(state, gatedWakePhrase)}
              </span>
            )}
          </Button>
        </Tooltip>
      ) : state === 'playing' && !error ? (
        // The waveform IS the control here: it has no padding of its own, so a
        // hover fill would sit flush against the bars and read as a glitch.
        // Press give and focus still arrive from `.pa-btn`.
        <Tooltip content="Go hands-free">
          <Button size="legacy"
            colors={colors}
            variant="bare"
            onClick={() => void setHandsFree(true)}
            aria-label="Go hands-free"
            style={{
              '--pa-btn-bg': 'transparent',
              '--pa-btn-border': 'transparent',
              '--pa-btn-bg-hover': 'transparent',
              '--pa-btn-border-hover': 'transparent',
              '--pa-btn-bg-active': 'transparent',
              '--pa-btn-pad': '0',
            } as CSSProperties}
          >
            <VoiceVisualizer getAnalyser={getAnalyser} active />
          </Button>
        </Tooltip>
      ) : showLabel ? (
        <span style={{
          fontSize: textSize.micro,
          color: error ? colors.danger : stateColor,
          whiteSpace: 'nowrap',
          maxWidth: 128,
          overflow: 'hidden',
          textOverflow: 'ellipsis',
        }}>
          {error || voiceStateLabel(state)}
        </span>
      ) : null}
    </div>
  );
}
