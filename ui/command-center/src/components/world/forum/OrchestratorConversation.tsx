import { useEffect, useState } from 'react';
import { useCommandCenter } from '../../../lib/store';
import { useDisplayChat, holdMessages } from '../../../lib/chatHold';
import { useHabitatTravel } from './habitatMotion';
import { stripVoiceDeliveryTags } from '../../../lib/voiceDeliveryTags';
import { api, extractText } from '../../../lib/api';
import { resolveCurrentChatSession } from '../../../lib/voiceHomeSession';

type TranscriptLine = { id: string; role: 'user' | 'assistant'; content: string };

/** The suite-wide current chat, which is what this voice conversation talks to.
 *  The dock's `chatMessages` belong to whatever chat the dock has open, so a
 *  long reply's "rest is on screen" text never showed here (live 2026-10-15). */
async function loadCurrentChatTranscript(): Promise<{ sessionId: string; lines: TranscriptLine[] }> {
  const id = await resolveCurrentChatSession();
  const session = await api.getSession(id);
  const lines = (session.conversation ?? [])
    .filter(m => m.metadata?.userVisible !== false)
    .map((m, i) => ({ id: m.id ?? `${i}`, role: m.role, content: extractText(m) }))
    .filter(m => m.content.trim().length > 0);
  return { sessionId: id, lines };
}

export function OrchestratorConversation({ name, onLeave }: { name: string; onLeave: () => void }) {
  const engine = useCommandCenter(s => s.voiceEngine);
  const conversation = useCommandCenter(s => s.voiceConversation);
  const messages = useDisplayChat();
  const turnRunning = useCommandCenter(s => s.isStreaming);
  const shown = useCommandCenter(s => s._holdShown);
  const travel = useHabitatTravel('henry');
  const [transcript, setTranscript] = useState(false);
  const [startError, setStartError] = useState('');
  const [voiceLines, setVoiceLines] = useState<TranscriptLine[] | null>(null);
  const [voiceSession, setVoiceSession] = useState<string | null>(null);
  const dockSession = useCommandCenter(s => s.chatSessionId);
  // Reload when the transcript opens and after every turn (each turn moves
  // the engine through processing/playing back to ready).
  useEffect(() => {
    if (!transcript) return;
    let alive = true;
    loadCurrentChatTranscript()
      .then(t => { if (alive) { setVoiceLines(t.lines); setVoiceSession(t.sessionId); } })
      .catch(() => { /* keep the last good transcript */ });
    return () => { alive = false; };
  }, [transcript, engine?.state]);
  // The stored transcript goes through the same hold: while a chat turn runs, its
  // text is not read out here either.
  const lines: Array<{ id: string; role: string; content: string }> = (voiceLines
    // The hold knows the DOCK's chat; it applies only when this is that chat.
    ? voiceSession !== dockSession ? voiceLines : holdMessages(voiceLines, { chatMessages: [], isStreaming: turnRunning, _holdShown: shown })
    : messages).filter(m => m.content?.trim());
  const active = !!engine && (engine.handsFree || !['idle', 'error'].includes(engine.state));
  const status = engine?.state === 'playing' ? 'Speaking' : engine?.state === 'recording' ? 'Listening to you' : engine?.state === 'processing' ? 'Thinking' : engine?.state === 'connecting' ? 'Connecting voice…' : active ? conversation?.wakeHint || 'Ready to listen' : 'A moment, face to face';
  const end = () => { if (engine) { void engine.setHandsFree(false); engine.deactivate(); } };
  useEffect(() => { const key=(event:KeyboardEvent)=>{if(event.key==='Escape'){event.preventDefault();end();onLeave();}};window.addEventListener('keydown',key);return()=>window.removeEventListener('keydown',key); }, [engine,onLeave]);
  return <section className="orchestrator-conversation" aria-label={`One on one with ${name}`}>
    <div className="orchestrator-conversation-heading"><span>At the Commons Table</span><button aria-label={active?'Leave table and end voice chat':'Leave table'} onClick={() => { end(); onLeave(); }}>Leave table <span aria-hidden="true">↗</span></button></div>
    <h2>{name}<span>Your orchestrator</span></h2>
    <p className="orchestrator-voice-state" role="status"><i data-speaking={engine?.state === 'playing'} />{travel?.moving ? `${name} is joining you…` : travel?.label.startsWith('No clear') || travel?.label.startsWith('Route occupied') ? travel.label : status}</p>
    <div className="orchestrator-conversation-actions">
      {active ? <><button onClick={end}>End voice chat</button>{(engine?.state === 'playing' || engine?.state === 'processing') && <button onClick={() => engine.interrupt()}>Let me speak</button>}</> : <button className="habitat-primary" disabled={!engine} onClick={() => { setStartError(''); void Promise.resolve(engine?.setHandsFree(true)).catch(e => setStartError(e instanceof Error ? e.message : String(e))); }}>Start voice chat</button>}
      <button aria-expanded={transcript} onClick={() => setTranscript(v => !v)}>{transcript ? 'Hide conversation' : 'Read conversation'}</button>
    </div>
    {!engine && <small>Voice is available in the Permagent app.</small>}
    {(engine?.error || startError) && <p role="alert">{engine?.error || startError}</p>}
    {transcript && <div className="orchestrator-transcript" aria-live="polite">{lines.length ? lines.slice(-8).map(m => <div key={m.id}><b>{m.role === 'user' ? 'You' : name}</b><p>{stripVoiceDeliveryTags(m.content)}</p></div>) : <p>Your conversation will appear here.</p>}</div>}
  </section>;
}
