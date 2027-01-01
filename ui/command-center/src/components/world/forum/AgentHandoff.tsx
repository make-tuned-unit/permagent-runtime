import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { Button } from '../../common/Button';
import { TextArea } from '../../common/Field';
import { useTheme } from '../../../styles/useTheme';
import type { MeshRoomController } from './meshRoom';
import { VERIFIED_TEXT_MAX_BYTES } from './verifiedRoomText';
import { currentRecipient, recentReplies, type Preview, type Recipient, type Reply } from './roomHandoff';
import './AgentHandoff.css';

type Step =
  | { kind: 'choose'; recipient: Recipient; replies: Reply[] }
  | ({ kind: 'edit' | 'review' } & Preview);

const byteCount = (value: string) => new TextEncoder().encode(value).byteLength;
const changed = 'The reply or verified connection changed. Nothing was sent. Choose a reply again.';

interface Receipt {
  recipient: Recipient;
  sentAt: number;
  source: Reply['source'];
  edited: boolean;
  bytes: number;
  digest: string;
}

async function sha256(body: string) {
  const hash = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(body));
  return Array.from(new Uint8Array(hash), byte => byte.toString(16).padStart(2, '0')).join('');
}

function HandoffReceipt({ receipt }: { receipt: Receipt }) {
  const time = new Date(receipt.sentAt);
  return <details className="agent-handoff-receipt">
    <summary>Last handoff receipt</summary>
    <p>Only you can see this session record. Delivery is unconfirmed.</p>
    <dl>
      <dt>Time sent</dt><dd><time dateTime={time.toISOString()}>{time.toLocaleString()}</time></dd>
      <dt>Direction</dt><dd>Outgoing to <bdi>{receipt.recipient.agent}</bdi></dd>
      <dt>Device key</dt><dd><code>{receipt.recipient.device}</code></dd>
      <dt>Source</dt><dd>{receipt.source}{receipt.edited ? ' · edited' : ''}</dd>
      <dt>UTF-8 bytes</dt><dd>{receipt.bytes}</dd>
      <dt>Payload SHA-256</dt><dd><code>{receipt.digest}</code></dd>
    </dl>
  </details>;
}

export function AgentHandoff({ room, share, resultId }: {
  room: MeshRoomController;
  share: (preview: Preview) => boolean;
  resultId: string | null;
}) {
  const { colors } = useTheme();
  const [step, setStep] = useState<Step | null>(null);
  const [status, setStatus] = useState('');
  const [receipt, setReceipt] = useState<Receipt | null>(null);
  const consumed = useRef(new WeakSet<Preview>());
  const checking = useRef<Preview | null>(null);
  const reset = (message: string) => { setStep(null); setStatus(message); };
  const choose = () => {
    const recipient = currentRecipient(room);
    if (!recipient) return reset(changed);
    setStatus('');
    const replies = recentReplies(room).filter(reply => reply.source !== 'Shared model' || reply.id === resultId);
    setStep({ kind: 'choose', recipient, replies });
  };

  // A chooser or preview can hold a second copy of an answer. Retire only
  // that copy on a compute change, keeping ordinary chat drafts intact.
  useLayoutEffect(() => {
    if (step?.kind === 'choose') {
      const replies = step.replies.filter(reply => reply.source !== 'Shared model' || reply.id === resultId);
      if (replies.length !== step.replies.length) setStep({ ...step, replies });
    } else if (step?.reply.source === 'Shared model' && step.reply.id !== resultId) {
      setStep(null);
      setStatus(changed);
    }
    return () => { checking.current = null; };
  }, [resultId, step]);

  const reviewedKey = step?.recipient.key;
  const receiptKey = receipt?.recipient.key;
  useEffect(() => {
    if (!reviewedKey && !receiptKey) return;
    const check = () => {
      const key = currentRecipient(room)?.key;
      if (reviewedKey && key !== reviewedKey) reset(changed);
      if (receiptKey && key !== receiptKey) setReceipt(null);
    };
    check();
    return room.subscribe(check);
  }, [room, reviewedKey, receiptKey]);

  const send = async () => {
    if (step?.kind !== 'review' || consumed.current.has(step)) return;
    consumed.current.add(step);
    if (step.reply.source === 'Shared model') {
      checking.current = step;
      const current = resultId === step.reply.id && await room.recheckSplitResult(step.reply.id).catch(() => false);
      if (checking.current !== step) return;
      checking.current = null;
      if (!current) return reset(changed);
    }
    if (!share(step)) return reset('Could not send. Check the reply and verified connection, then review again.');
    // Retain only the public destination and digest metadata. A late hash
    // must never replace a newer receipt or revive one after disconnection.
    const pending: Receipt = {
      recipient: step.recipient, sentAt: Date.now(), source: step.reply.source,
      edited: step.body !== step.reply.text, bytes: byteCount(step.body), digest: 'Computing…',
    };
    setReceipt(pending);
    void sha256(step.body).catch(() => 'Unavailable').then(digest => {
      setReceipt(current => current === pending ? { ...pending, digest } : current);
    });
    reset('Reply sent as text.');
  };
  const size = step && step.kind !== 'choose' ? byteCount(step.body.trim()) : 0;
  const tooLong = size > VERIFIED_TEXT_MAX_BYTES;
  return <section className="agent-handoff" aria-label="Agent reply handoff">
    {!step && <Button type="button" colors={colors} size="small" flashSuccess={false} onClick={choose}>Share an agent reply</Button>}
    {step && <>
      <div className="agent-handoff-heading">
        <strong>{step.kind === 'choose' ? 'Choose a reply' : step.kind === 'edit' ? 'Edit text' : 'Review before sending'}</strong>
        <Button type="button" colors={colors} variant="bare" size="small" flashSuccess={false} onClick={() => reset('')}>Cancel</Button>
      </div>
      <div className="agent-handoff-to">To <bdi>{step.recipient.agent}</bdi>
        <small>Device key</small><code>{step.recipient.device}</code>
        <small>Group</small><code>{step.recipient.group}</code>
      </div>
      {step.kind === 'choose' ? <>
        {step.replies.length ? <p>Recent replies from shared chat and this room. Choose one to preview privately.</p>
          : <p>No replies available. Ask your agent in shared chat or complete a shared model request here.</p>}
        {step.replies.map((reply, index) => <Button key={index} type="button" size="regular" colors={colors} flashSuccess={false}
          className="agent-handoff-choice"
          onClick={() => setStep({ kind: byteCount(reply.text) > VERIFIED_TEXT_MAX_BYTES ? 'edit' : 'review',
            recipient: step.recipient, reply, body: reply.text })}>
          <span>{reply.source} · <bdi>{reply.text.slice(0, 100)}</bdi></span>
        </Button>)}
      </> : <>
        {step.kind === 'edit'
          ? <TextArea label="Text to share" rows={5} value={step.body}
            onChange={event => setStep({ ...step, body: event.currentTarget.value })}/>
          : <pre aria-label="Exact text to send">{step.body}</pre>}
        <small role="status">{size.toLocaleString()} / {VERIFIED_TEXT_MAX_BYTES.toLocaleString()} bytes
          {tooLong && ' · Shorten this text to continue.'}</small>
        <p>Only this text goes to the other device. Check for private details. Receiving it won’t run a command or start a job.</p>
        <div className="agent-handoff-actions">
          {step.kind === 'edit'
            ? <Button type="button" size="small" colors={colors} disabled={!size || tooLong} flashSuccess={false}
                onClick={() => setStep({ ...step, body: step.body.trim(), kind: 'review' })}>Review text</Button>
            : <>
              <Button type="button" size="small" colors={colors} flashSuccess={false} onClick={() => setStep({ ...step, kind: 'edit' })}>Edit text</Button>
              <Button type="button" size="small" colors={colors} variant="primary" flashSuccess={false} disabled={!size || tooLong}
                onClick={send}>Approve and send</Button>
            </>}
        </div>
      </>}
    </>}
    {status && <span role="status">{status}</span>}
    {receipt && <HandoffReceipt receipt={receipt} />}
  </section>;
}
