import { useEffect, useMemo, useState } from 'react';
import { FiClock, FiPauseCircle } from 'react-icons/fi';
import { useCommandCenter, type ChatMessage } from '../../lib/store';
import { font, space, tabularNums, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { isDesktopCall } from '../tool-results/ToolApprovalActions';

export const WAITING_FOR_OWNER_LABEL = 'Waiting for you to approve or deny above';
export const CONTINUING_DESKTOP_LABEL = 'Switch back to the app to continue';

// Only describe events the client has seen. In particular, a timer cannot
// tell us that a provider is healthy or that a tool is still making progress.
function replyStatus(messages: ChatMessage[], streamId: string | null) {
  let desktop = false;
  let tools = 0;
  let replying = false;
  for (const message of messages) {
    if (message.id === streamId && message.content) replying = true;
    if (!message.tool_calls) continue;
    for (const call of message.tool_calls) {
      if (!call.live || call.result !== undefined) continue;
      if (call.awaitingApproval) {
        if (!call.approvalAnswered) return WAITING_FOR_OWNER_LABEL;
        if (isDesktopCall(call.name)) desktop = true;
      } else tools++;
    }
  }
  if (desktop) return CONTINUING_DESKTOP_LABEL;
  if (tools) return tools === 1 ? 'Waiting for a tool' : 'Waiting for ' + tools + ' tools';
  return replying ? 'Replying' : 'Waiting for a reply';
}

function Elapsed() {
  const [seconds, setSeconds] = useState(0);
  useEffect(() => {
    const started = Date.now();
    let timer: number | undefined;
    function resume() {
      window.clearInterval(timer);
      if (document.hidden) return;
      const update = () => setSeconds(Math.floor((Date.now() - started) / 1000));
      update();
      timer = window.setInterval(update, 1000);
    }
    resume();
    document.addEventListener('visibilitychange', resume);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener('visibilitychange', resume);
    };
  }, []);
  if (seconds < 3) return null;
  const elapsed = seconds < 60 ? seconds + 's' : Math.floor(seconds / 60) + 'm ' + seconds % 60 + 's';
  return <span style={tabularNums}>{elapsed}</span>;
}

export function StreamingIndicator() {
  const { colors } = useTheme();
  const messages = useCommandCenter(s => s.chatMessages);
  const streamId = useCommandCenter(s => s._streamingMessageId);
  const status = useMemo(() => replyStatus(messages, streamId), [messages, streamId]);
  const waiting = status === WAITING_FOR_OWNER_LABEL;
  const Icon = waiting ? FiPauseCircle : FiClock;
  return <div style={{ display: 'flex', alignItems: 'center', gap: space.sm, fontFamily: font.body,
    fontSize: textSize.caption, color: waiting ? colors.accentText : colors.textMuted, paddingBlock: space.xs }}>
    <Icon aria-hidden="true" size={14} style={{ flexShrink: 0 }} />
    <span role="status">{status}</span>
    {!waiting && <Elapsed />}
  </div>;
}
