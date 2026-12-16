import { lazy, memo, Suspense } from 'react';
import { stripVoiceDeliveryTags } from '../../lib/voiceDeliveryTags';

type Props = { content: string };

function PlainText({ content }: Props) {
  return <p className="my-1 whitespace-pre-wrap">{stripVoiceDeliveryTags(content)}</p>;
}

// Keep the reply readable even if an update removes the formatted-text chunk.
// PlainText never renders HTML, links or images.
const RichText = lazy(async () => {
  try {
    return { default: (await import('./MarkdownContent')).MarkdownContent };
  } catch {
    return { default: PlainText };
  }
});

// Only short-circuit one plain paragraph. Conservatively route possible
// Markdown, GFM autolinks and delivery tags through the existing renderer.
export function needsMarkdown(text: string) {
  return /[\r\n\t\\`*_~[\]<>&@|:]/.test(text)
    || /^(?: {4}| {0,3}(?:[#>+\-]|\d+[.)]))|\bwww\./i.test(text);
}

export const DeferredMarkdown = memo(function DeferredMarkdown({ content }: Props) {
  if (!needsMarkdown(content)) return <p className="my-1">{content}</p>;
  return <Suspense fallback={<PlainText content={content} />}>
    <RichText content={content} />
  </Suspense>;
});
