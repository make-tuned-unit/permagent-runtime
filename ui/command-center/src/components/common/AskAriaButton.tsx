import { FiMessageCircle } from 'react-icons/fi';
import { Button } from './Button';
import { useTheme } from '../../styles/useTheme';
import { usePersona } from '../settings/useSettings';
import { useOrchestratorName } from '../world/shared/useOrchestratorName';
import { askAbout } from '../../lib/askAria';
import { space } from '../../styles/tokens';

/**
 * "Ask <agent> about this" beside a decision or a finding. It prefills the
 * chat draft with `question` (see lib/askAria) and opens the chat; it sends nothing.
 * A decision keeps its conversation in its Review (`onAsk`), never in the main chat.
 */
export function AskAriaButton({ question, subject, className, onAsk, hint }: {
  question: string; subject: string; className?: string;
  /** A surface that already owns a conversation about its subject (a decision's review) opens that instead of the chat. */
  onAsk?: () => void;
  hint?: string;
}) {
  const { colors } = useTheme();
  const { data: persona } = usePersona();
  const configured = useOrchestratorName();
  const name = persona?.display_name ?? configured ?? 'your agent';
  return (
    <Button
      colors={colors} type="button" variant="ghost" size="regular" flashSuccess={false} className={className}
      data-testid="ask-agent"
      aria-label={`Ask ${name} about this: ${subject}`}
      title={hint ?? 'Opens the chat with a question written for you. Nothing is sent until you send it.'}
      onClick={() => (onAsk ? onAsk() : askAbout(question))}
    >
      <FiMessageCircle size={14} aria-hidden style={{ marginRight: space.sm }} />
      Ask {name} about this
    </Button>
  );
}
