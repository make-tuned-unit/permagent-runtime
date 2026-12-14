/**
 * The write-up as a page: opaque content set for reading (15px at the reading
 * leading, hierarchy from spacing and weight, no boxes). The text is untrusted
 * (a model and other people wrote it): the untrusted markdown renderer draws it,
 * so there are no images and only http(s) links. Times beside lines need data
 * that does not exist yet (§2.5), so there is no gutter.
 */
import { useTheme } from '../../styles/useTheme';
import { MarkdownContent } from '../chat/MarkdownContent';
import { motionVars } from './motion';
import './meetings.css';

export function SummaryView({ markdown, dimmed }: { markdown: string; dimmed?: boolean }) {
  const { colors } = useTheme();
  return (
    <div className="ms-summary" data-dim={dimmed ? 'true' : undefined}
      style={{ ...motionVars, '--ms-fg': colors.text, '--ms-dim': colors.textDim } as React.CSSProperties}>
      <MarkdownContent untrusted content={markdown} />
    </div>
  );
}
