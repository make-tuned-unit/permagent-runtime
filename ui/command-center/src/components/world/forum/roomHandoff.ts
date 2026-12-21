import { useCommandCenter, type ChatMessage } from '../../../lib/store';
import { selectDisplayChat } from '../../../lib/chatHold';
import type { MeshRoomController } from './meshRoom';
import { VerifiedRoomTextSession } from './verifiedRoomText';

export interface Reply {
  source: 'Shared chat' | 'Shared model';
  session: string | null;
  id: string;
  text: string;
}

/** Only the answer field is eligible. Never serialize a chat message, a job,
 * the model's internal reasoning, or the prompt that produced the answer. */
function chatAnswer(message: ChatMessage, streamingId: string | null) {
  if (message.role !== 'assistant' || message.id === streamingId || message.notice) return '';
  // World can show an aggregate with progress reports before a tool call.
  // Only offer its marked final answer, matching the spoken-reply boundary.
  const start = message.liveAnswerStart ?? 0;
  if ((message.tool_calls?.length && !start) || !Number.isSafeInteger(start) || start < 0) return '';
  return message.content.slice(start).trim();
}

export function recentReplies(room: MeshRoomController): Reply[] {
  const state = useCommandCenter.getState();
  const { chatSessionId, _streamingMessageId, isStreaming } = state;
  // Same hold as every chat surface: nothing of a running turn is offered.
  const chatMessages = selectDisplayChat(state);
  const { splitJob, roomId } = room.getSnapshot();
  const replies: Reply[] = [];
  if (splitJob.phase === 'complete' && splitJob.role === 'rank0' && splitJob.jobId && splitJob.answer?.trim()
    && splitJob.resultExpiresAt !== undefined && Number.isFinite(splitJob.resultExpiresAt) && splitJob.resultExpiresAt > Date.now()) {
    replies.push({ source: 'Shared model', session: roomId, id: splitJob.jobId, text: splitJob.answer.trim() });
  }
  // A turn adopted from another window can stream without a local message ID.
  // Leave chat out of the picker until its source can be identified.
  if (isStreaming && !_streamingMessageId) return replies;
  for (let i = chatMessages.length - 1; i >= 0 && replies.length < 6; i--) {
    const message = chatMessages[i];
    const text = chatAnswer(message, _streamingMessageId);
    if (text) replies.push({ source: 'Shared chat', session: chatSessionId, id: message.id, text });
  }
  return replies;
}

export function currentRecipient(room: MeshRoomController) {
  const view = room.getSnapshot();
  if (view.phase !== 'connected' || view.trust !== 'verified' || !view.peerPresent) return null;
  const b = room.getVerifiedPeerBinding();
  if (!b || b.roomId !== view.roomId || b.peerAgentId !== view.peerAgent ||
      b.peer.agentId !== b.peerAgentId || b.peer.deviceKeyId !== b.peerDeviceKeyId ||
      !Number.isFinite(b.expiresAt) || b.expiresAt <= Date.now()) return null;
  return {
    agent: b.peerAgentId, device: b.peerDeviceKeyId, group: b.groupId,
    key: JSON.stringify([b.groupId, b.membershipEpoch, b.roomId, b.sessionId, b.expiresAt,
      b.local.agentId, b.local.deviceKeyId, b.peerAgentId, b.peerDeviceKeyId,
      b.localDtlsFingerprint, b.remoteDtlsFingerprint]),
  };
}

export type Recipient = NonNullable<ReturnType<typeof currentRecipient>>;
export interface Preview { recipient: Recipient; reply: Reply; body: string }

/** Use the normal session for history and transport. Check again at publish:
 * the adapter's own refresh may observe a replacement verified device even
 * when it has the same agent name. A review is good for one send only. */
export function createRoomText(room: MeshRoomController) {
  let approval: Preview | null = null;
  const session = new VerifiedRoomTextSession({
    getVerifiedPeerBinding: () => room.getVerifiedPeerBinding(),
    subscribeVerifiedText: listener => room.subscribeVerifiedText(listener),
    publishVerifiedText: body => {
      if (approval && (body !== approval.body || currentRecipient(room)?.key !== approval.recipient.key)) {
        throw new Error('The reviewed recipient or text changed.');
      }
      room.publishVerifiedText(body);
    },
  });
  function share(preview: Preview) {
    if (approval || currentRecipient(room)?.key !== preview.recipient.key) return false;
    const { reply } = preview;
    if (!recentReplies(room).some(item => item.source === reply.source && item.session === reply.session
      && item.id === reply.id && item.text === reply.text)) return false;
    approval = preview;
    try { return session.send(preview.body).ok; }
    finally { approval = null; }
  }
  return { session, share };
}
