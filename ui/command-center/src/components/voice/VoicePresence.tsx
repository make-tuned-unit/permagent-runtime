import { useCommandCenter } from '../../lib/store';
import { useFloatActive } from '../../lib/floatHenryState';
import { useHasVoiceSurface } from '../../lib/voiceSurfaces';
import { showPresenceOrb } from '../../lib/voicePresence';
import './voicePresence.css';
import { Button } from '../common/Button';
import { useTheme } from '../../styles/useTheme';

const LABEL: Record<string, string> = {
  recording: 'Listening', processing: 'Thinking', playing: 'Speaking', connecting: 'Connecting', ready: 'Listening',
};

/** The small orb that stands in for Henry on every other tab while voice is
 *  live: listening / thinking / speaking, and a way to end. */
export function VoicePresence() {
  const { colors } = useTheme();
  const engine = useCommandCenter(s => s.voiceEngine);
  const phase = useCommandCenter(s => s.voicePresence?.phase ?? 'world_seated');
  const worldConversation = useCommandCenter(s => s.worldConversationActive);
  const chatOrbVisible = useCommandCenter(s => !!s.voiceConversation && s.chatDockOpen && !s.chatWindowOpen);
  const floatShown = useFloatActive();
  const chatWindowOpen = useCommandCenter(s => s.chatWindowOpen);
  const surfaceShown = useHasVoiceSurface();
  const voiceLive = !!engine && (engine.handsFree || !['idle', 'error'].includes(engine.state));
  if (!engine || !showPresenceOrb({ voiceLive, phase, worldConversation, chatOrbVisible, floatShown, chatWindowOpen, surfaceShown })) return null;
  const label = engine.state === 'ready' && !engine.handsFree ? 'Voice ready' : LABEL[engine.state] ?? 'Voice active';
  const end = () => { void engine.setHandsFree(false); engine.deactivate(); };
  return (
    <Button
      colors={colors}
      variant="bare"
      size="regular"
      flashSuccess={false}
      className="voice-presence-orb"
      data-state={engine.state}
      aria-label={`Voice active, ${label}. Tap to end`}
      onClick={end}
    >
      <span className="voice-presence-orb__live" aria-live="polite">{label}</span>
    </Button>
  );
}
