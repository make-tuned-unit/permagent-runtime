/**
 * Settings, Preferences, Meetings: the master switch for call offers and the list of what the owner
 * told Permagent never to offer for (design §3.9), each with a Remove. The list is the shell's own
 * (it is persisted there); this only shows it and asks it to forget an entry.
 */
import { useEffect } from 'react';
import { textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { Toggle } from '../common/Toggle';
import { useCallOfferStore } from '../../lib/callOfferStore';
import { neverList } from '../../lib/callDetect';
import { Row, Section } from './atoms';

export function CallOfferSettings() {
  const { colors } = useTheme();
  const enabled = useCallOfferStore(s => s.state.config.enabled);
  const never = useCallOfferStore(s => s.state.config.never);
  const setEnabled = useCallOfferStore(s => s.setEnabled);
  const removeNever = useCallOfferStore(s => s.removeNever);
  const setNever = useCallOfferStore(s => s.setNever);
  // The shell holds the list; read it whenever this pane opens.
  useEffect(() => { let on = true; void neverList().then(l => { if (on && l) setNever(l); }); return () => { on = false; }; }, [setNever]);
  return (
    <>
      <Section title="Meetings" sub="Permagent only looks at which tab or app is using the microphone or camera, and at your calendar. Nothing is recorded until you press Start.">
        <Row label="Offer to take notes when a call starts" hint="The Record button always works, whatever this is set to.">
          <Toggle on={enabled} onChange={setEnabled} label="Offer to take notes when a call starts" />
        </Row>
      </Section>
      <Section title="Calls Permagent stays quiet about">
        {never.length === 0 ? (
          <div style={{ fontSize: textSize.caption, color: colors.textMuted, lineHeight: 1.5 }}>
            Nothing yet. When you choose Never for a site or app on an offer, it is listed here.
          </div>
        ) : never.map(n => (
          <Row key={`${n.kind}:${n.id}`} label={n.label} hint={n.kind === 'host' ? 'Website' : 'App'}>
            <Button colors={colors} variant="bare" size="regular" flashSuccess={false} aria-label={`Remove ${n.label}`} onClick={() => removeNever(n)} style={{ '--pa-btn-fg': colors.accentText } as React.CSSProperties}>Remove</Button>
          </Row>
        ))}
      </Section>
    </>
  );
}
