import { Children, isValidElement, useState, type AnchorHTMLAttributes, type CSSProperties, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { Lightbox } from './Lightbox';
import { defaultUrlTransform, type Components } from 'react-markdown';
import { getApiBaseUrl } from '../../lib/api';
import { useTheme } from '../../styles/useTheme';

// ReactMarkdown's default filter drops even local object URLs. Keep the
// exception specific to pictures, never to clickable links.
export function pictureUrl(url: string, key: string): string {
  if (key === 'src' && /^(?:data:image\/|blob:)/i.test(url)) return url;
  return defaultUrlTransform(url);
}

export function hostOf(url: string): string | null {
  try { return new URL(url).host.toLowerCase(); } catch { return null; }
}

export const MarkdownPicture: Components['img'] = ({ src, alt }) => {
  const label = alt || 'Picture';
  if (typeof src !== 'string' || !src) return <span>{label}</span>;
  if (/^(?:data:image\/|blob:)/i.test(src)) return <img src={src} alt={label} />;
  const host = /^https?:\/\//i.test(src) && hostOf(src);
  if (!host) return <span>{label}</span>;
  const url = new URL(src);
  let daemonOrigin: string | undefined;
  try {
    daemonOrigin = new URL(getApiBaseUrl() || window.location.origin, window.location.href).origin;
  } catch {
    // Without a valid local origin every web picture needs a click.
  }
  if (url.origin === daemonOrigin && !url.username && !url.password) {
    return <img src={src} alt={label} />;
  }
  // Key by the complete URL. A streamed replacement at the same position
  // needs another click, even if only its query string changed.
  return <RemotePicture key={src} src={src} label={label} host={host} />;
};

function containsPicture(children: ReactNode): boolean {
  return Children.toArray(children).some(child => isValidElement<{ children?: ReactNode }>(child)
    && (child.type === MarkdownPicture || containsPicture(child.props.children)));
}

// Keep a link around a picture reachable without nesting a button in an anchor.
export function MarkdownLink({ children, ...props }: AnchorHTMLAttributes<HTMLAnchorElement>) {
  if (!containsPicture(children)) return <a {...props}>{children}</a>;
  const host = props.href && hostOf(props.href);
  return <>{children}{' '}<a {...props}>{host ? 'Open link to ' + host : 'Open link'}</a></>;
}

function RemotePicture({ src, label, host }: { src: string; label: string; host: string }) {
  const [shown, setShown] = useState(false);
  const [large, setLarge] = useState(false);
  const { colors } = useTheme();
  return (
    <>
      <button type="button" className="pa-btn pa-btn--composite inline-flex flex-col items-center justify-center gap-1 rounded-lg align-middle overflow-hidden text-pa-caption"
        style={{ width: 'min(100%, 20rem)', height: '9rem', '--pa-btn-pad': '0', '--pa-btn-bg': colors.surface, '--pa-btn-border': colors.border } as CSSProperties}
        aria-label={shown ? 'View larger picture from ' + host : 'Show picture from ' + host}
        onClick={event => {
          event.preventDefault();
          event.stopPropagation();
          if (shown) setLarge(true);
          else setShown(true);
        }}>
        {shown ? <img src={src} alt={label} referrerPolicy="no-referrer" className="w-full h-full object-contain" /> : <>
          <bdi className="max-w-full truncate px-2">{label}</bdi>
          <bdi dir="ltr" className="max-w-full overflow-auto px-2" style={{ color: colors.textMuted }}>{host}</bdi>
          <span style={{ color: colors.accentText }}>Show picture</span>
        </>}
      </button>
      {large && createPortal(<Lightbox images={[src]} startIndex={0} onClose={() => setLarge(false)} />, document.body)}
    </>
  );
}
