import { isValidElement, useMemo, type ReactNode } from 'react';
import ReactMarkdown, { type Components } from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { CodeBlock } from './CodeBlock';
import { hostOf, MarkdownLink, MarkdownPicture, pictureUrl } from './MarkdownPicture';
import { font, alpha } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { useBrowserNavigate } from '../../hooks/useBrowserNavigate';
import { stripVoiceDeliveryTags } from '../../lib/voiceDeliveryTags';

/** Visible link text that reads as a URL or host (so it can disguise where the
 *  link really goes). */
const URLISH_TEXT = /^(?:https?:\/\/)?(?:[a-z0-9-]+\.)+[a-z]{2,}(?::\d+)?(?:[/?#]|$)/i;

function nodeText(node: ReactNode): string {
  if (node == null || typeof node === 'boolean') return '';
  if (typeof node === 'string' || typeof node === 'number') return String(node);
  if (Array.isArray(node)) return node.map(nodeText).join('');
  if (isValidElement(node)) return nodeText((node.props as { children?: ReactNode }).children);
  return '';
}

/** Let inline code wrap where a person would: after `/`, `_`, `-` and `.`
 *  (spaces already wrap). A `<wbr>` is a break opportunity with no character of
 *  its own, so copying still yields the exact original text. A single part
 *  wider than the line still breaks mid-word, via `overflow-wrap: anywhere`. */
export function withSoftBreaks(children: ReactNode): ReactNode {
  if (typeof children === 'string') {
    // After a slash; after `_`, `-` or `.` only between letters or digits, so `.venv` and `--flag` stay whole.
    const parts = children.split(/(\/(?=[^\s/])|(?<=[A-Za-z0-9])[_.-](?=[A-Za-z0-9]))/);
    if (parts.length === 1) return children;
    return parts.map((part, i) => (i % 2 === 1 ? [part, <wbr key={i} />] : part));
  }
  if (Array.isArray(children)) return children.map(withSoftBreaks);
  return children;
}

/**
 * `untrusted` is for text that other people or a model wrote (meeting notes,
 * transcripts): it never fetches or links anything beyond a plain http(s)
 * link. Images render as inert text (alt + URL); only `http:`/`https:` hrefs
 * become links (everything else is text); a link whose visible text looks like
 * a different URL shows its real host; voice-delivery tags are kept as written;
 * and single line breaks are preserved. In ordinary answers remote pictures
 * are loaded individually at the reader's request.
 */
export function MarkdownContent({ content, untrusted = false }: { content: string; untrusted?: boolean }) {
  const { colors } = useTheme();
  const openInBrowser = useBrowserNavigate();
  // Stable parent components keep a clicked picture mounted during streaming.
  const components = useMemo<Components>(() => {
    const untrustedComponents: Components = untrusted ? {
      img({ src, alt }) {
        const url = typeof src === 'string' ? src : '';
        return <span>{`[image: ${alt || 'untitled'}${url ? ` ${url}` : ''}]`}</span>;
      },
      a({ href, children }) {
        const host = typeof href === 'string' && /^https?:\/\//i.test(href) ? hostOf(href) : null;
        if (!host) return <span>{children}</span>;
        const text = nodeText(children).trim();
        const textHost = URLISH_TEXT.test(text) ? hostOf(/^https?:\/\//i.test(text) ? text : `http://${text}`) : null;
        // `host` never includes userinfo (`https://zoom.us@evil.example` is evil.example).
        let hasUserinfo = false;
        try { const u = new URL(href!); hasUserinfo = !!(u.username || u.password); } catch { /* host parsed above */ }
        // Anything whose visible text is not exactly where it goes shows the real host.
        const mismatch = hasUserinfo || !(text === href || (textHost !== null && textHost === host));
        return (
          <>
            <a
              href={href}
              rel="noopener noreferrer"
              onClick={(e) => { e.preventDefault(); openInBrowser(href!); }}
              className="underline transition-colors cursor-pointer hover:opacity-80"
              style={{ color: colors.accentText }}
            >
              {children}
            </a>
            {mismatch && <span style={{ opacity: 0.7 }}>{` (${host})`}</span>}
          </>
        );
      },
      p({ children }) {
        return <p className="my-1" style={{ whiteSpace: 'pre-line' }}>{children}</p>;
      },
      li({ children }) {
        return <li style={{ whiteSpace: 'pre-line' }}>{children}</li>;
      },
    } : {};
    return {
      img: MarkdownPicture,
      code({ className, children, ...props }) {
        const match = /language-(\w+)/.exec(className || '');
        const inline = !match;
        if (inline) {
          return (
            <code
              className="rounded px-1 py-0.5 text-pa-caption"
              style={{ backgroundColor: colors.codeBg, color: colors.codeText, wordBreak: 'normal', overflowWrap: 'anywhere', fontFamily: font.mono }}
              {...props}
            >
              {withSoftBreaks(children)}
            </code>
          );
        }
        return <CodeBlock language={match[1]} code={String(children).replace(/\n$/, '')} />;
      },
      pre({ children }) {
        return <>{children}</>;
      },
      a({ href, children }) {
        // Route http(s) links to the in-app browser (Build tab) rather than
        // the system browser, so the agent can read the page and guide setup.
        // Non-web links (mailto:, relative) keep default behavior.
        const isWeb = !!href && /^https?:\/\//i.test(href);
        return (
          <MarkdownLink
            href={href}
            target={isWeb ? undefined : '_blank'}
            rel="noopener noreferrer"
            onClick={isWeb ? (e) => { e.preventDefault(); openInBrowser(href!); } : undefined}
            className="underline transition-colors cursor-pointer hover:opacity-80"
            style={{ color: colors.accentText }}
          >
            {children}
          </MarkdownLink>
        );
      },
      table({ children }) {
        return (
          <div className="overflow-x-auto my-2">
            <table className="min-w-full text-pa-micro" style={{ border: `1px solid ${colors.border}` }}>{children}</table>
          </div>
        );
      },
      th({ children }) {
        return (
          <th
            className="px-2 py-1 text-left"
            style={{ border: `1px solid ${colors.border}`, backgroundColor: colors.surface, color: colors.textMuted, fontFamily: font.display, fontWeight: 600 }}
          >
            {children}
          </th>
        );
      },
      td({ children }) {
        return <td className="px-2 py-1" style={{ border: `1px solid ${colors.border}` }}>{children}</td>;
      },
      ul({ children }) {
        return <ul className="list-disc pl-4 my-1 space-y-0.5">{children}</ul>;
      },
      ol({ children }) {
        return <ol className="list-decimal pl-4 my-1 space-y-0.5">{children}</ol>;
      },
      blockquote({ children }) {
        return (
          <blockquote
            className="pl-3 my-2 italic"
            style={{ borderLeft: `2px solid ${alpha(colors.cyan, 0.4)}`, color: colors.textMuted }}
          >
            {children}
          </blockquote>
        );
      },
      p({ children }) {
        return <p className="my-1">{children}</p>;
      },
      hr() {
        return <hr className="my-2" style={{ borderColor: colors.border }} />;
      },
      ...untrustedComponents,
    };
  }, [colors, openInBrowser, untrusted]);
  return (
    <ReactMarkdown remarkPlugins={[remarkGfm]} components={components} urlTransform={untrusted ? undefined : pictureUrl}>
      {untrusted ? content : stripVoiceDeliveryTags(content)}
    </ReactMarkdown>
  );
}
