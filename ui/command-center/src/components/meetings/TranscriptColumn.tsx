/**
 * The transcript (D11): fetched only when opened, shown as PLAIN TEXT (other
 * people's speech: never markdown). Only a leading speaker label is emphasised,
 * by string handling. Times and jump-to-a-line need segment data (§2.5), so
 * lines carry no time yet.
 */
import { Fragment, useEffect, useMemo, useState } from 'react';
import { FiX } from 'react-icons/fi';
import { api } from '../../lib/api';
import { radius, readingLeading, space, textSize, type } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { IconButton } from '../common/IconButton';
import { SearchField } from '../common/Field';

const LABEL = /^\*\*(You|Others|Them):\*\*[ \t]?/;

export function parseTranscript(text: string): { who: 'You' | 'Them' | null; words: string }[] {
  return text.split('\n').filter(l => l.trim()).map(line => {
    const m = LABEL.exec(line);
    return m ? { who: m[1] === 'You' ? 'You' : 'Them', words: line.slice(m[0].length) } : { who: null, words: line };
  });
}

export function TranscriptColumn({ meetingId, version, onClose, showHeader = true }: {
  meetingId: string; version?: string | null; onClose?: () => void; showHeader?: boolean;
}) {
  const { colors } = useTheme();
  const [state, setState] = useState<{ kind: 'loading' } | { kind: 'error' } | { kind: 'ready'; text: string }>({ kind: 'loading' });
  const [find, setFind] = useState('');
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    let live = true;
    setState({ kind: 'loading' });
    api.getMeetingTranscript(meetingId).then(
      r => { if (live) setState({ kind: 'ready', text: r?.transcript ?? '' }); },
      () => { if (live) setState({ kind: 'error' }); },
    );
    return () => { live = false; };
  }, [meetingId, version, attempt]);
  const lines = useMemo(() => (state.kind === 'ready' ? parseTranscript(state.text) : []), [state]);
  const needle = find.trim().toLowerCase();
  const hits = needle ? lines.filter(l => l.words.toLowerCase().includes(needle)).length : 0;
  return (
    <aside aria-label="Transcript" style={{ minWidth: 0 }}>
      {showHeader && (
        <div style={{ display: 'flex', alignItems: 'center', gap: space.md, marginBottom: space.md }}>
          <h3 style={{ ...type.heading, margin: 0, flex: 1, color: colors.text }}>Transcript</h3>
          {onClose && <IconButton colors={colors} size="regular" label="Close transcript" onClick={onClose}><FiX size={14} /></IconButton>}
        </div>
      )}
      {state.kind === 'loading' && <div role="status" style={{ fontSize: textSize.body, color: colors.textMuted }}>Loading the transcript…</div>}
      {state.kind === 'error' && (
        <div role="alert" style={{ fontSize: textSize.body, color: colors.text, display: 'flex', alignItems: 'center', gap: space.md }}>
          Could not load the transcript.
          <Button colors={colors} size="regular" variant="ghost" onClick={() => setAttempt(n => n + 1)}>Try again</Button>
        </div>
      )}
      {state.kind === 'ready' && (
        <>
          <SearchField value={find} onChange={e => setFind(e.target.value)} placeholder="Find in this meeting" aria-label="Find in this meeting" style={{ width: '100%' }} />
          {needle && <div aria-live="polite" style={{ fontSize: textSize.caption, color: colors.textMuted, marginTop: space.md }}>{hits === 0 ? 'No matches' : `${hits} ${hits === 1 ? 'match' : 'matches'}`}</div>}
          <div role="region" aria-label="Transcript text" tabIndex={0} style={{ marginTop: space.xl, display: 'flex', flexDirection: 'column' }}>
            {lines.length === 0 && <span style={{ fontSize: textSize.body, color: colors.textMuted }}>The transcript is empty.</span>}
            {lines.map((l, i) => {
              const hit = needle && l.words.toLowerCase().includes(needle);
              return (
                <div key={i} style={{ padding: `${space.md}px ${space.md}px`, margin: `0 -${space.md}px`, borderRadius: radius.sm, background: hit ? colors.cyanSoft : 'transparent', fontSize: textSize.body, lineHeight: readingLeading, color: colors.text, overflowWrap: 'anywhere' }}>
                  {l.who ? <Fragment><span style={{ fontWeight: 600 }}>{l.who}</span>{' '}</Fragment> : null}{l.words}
                </div>
              );
            })}
          </div>
        </>
      )}
    </aside>
  );
}
