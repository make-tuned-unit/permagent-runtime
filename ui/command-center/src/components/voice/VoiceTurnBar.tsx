import { useCommandCenter } from '../../lib/store';
import { radius, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';

/** Keep recovery and mode controls out of the narrow message input row. */
export function VoiceTurnBar() {
  const engine = useCommandCenter(s => s.voiceEngine);
  const { colors } = useTheme();
  if (!engine || engine.handsFree) return null;
  const failed = engine.state === 'error' || (engine.state === 'idle' && Boolean(engine.error));
  if (!failed && engine.state !== 'ready') return null;
  return <div style={{
    display: 'flex', alignItems: 'center', gap: space.sm, flexWrap: 'wrap',
    background: colors.fillSubtle, padding: space.sm, borderRadius: radius.md, marginBottom: space.md,
  }}>
    <span role={failed ? 'alert' : 'status'} style={{
      flex: '1 1 128px', fontSize: textSize.caption, lineHeight: 1.4,
      overflowWrap: 'anywhere', color: failed ? colors.danger : colors.text,
    }}>
      {failed ? engine.error || 'Voice disconnected. You can keep typing.' : engine.error || 'Hold the mic or Space to talk. Release to send.'}
    </span>
    {failed
      ? <Button type="button" colors={colors} size="small" variant="ghost" onClick={() => { void engine.activate(); }}>Retry voice</Button>
      : <Button type="button" colors={colors} size="small" variant="ghost"
          aria-label="Go hands-free and listen for speech" onClick={() => { void engine.setHandsFree(true); }}>Hands-free</Button>}
    <Button type="button" colors={colors} size="small" variant="ghost"
      onClick={() => engine.deactivate()}>{failed ? 'Dismiss' : 'End voice'}</Button>
  </div>;
}
