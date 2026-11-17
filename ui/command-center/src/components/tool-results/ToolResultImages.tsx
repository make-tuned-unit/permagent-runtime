/**
 * Images a tool returned for the user, shown on the tool card.
 *
 * The chat used to keep only the text of a tool result, so an image a tool
 * produced (the attachment reader, image generation) was dropped on the way
 * into the store and the card showed a JSON blob instead. These render through
 * the same `ImageMessage`/`Lightbox` pair as images on a message.
 *
 * Two sources, one look:
 *  - inline base64 (`data`) becomes a `data:` URL;
 *  - an attachment reference is fetched through the authed attachment route
 *    and shown as an object URL (an `<img src>` cannot carry the daemon's
 *    bearer token — the PostMedia pattern), revoked on unmount.
 *
 * They sit OUTSIDE the card's disclosure: the image is the result, and a
 * collapsed card that hides it would make the user open every card to see it.
 */

import { useEffect, useState } from 'react';
import { FiImage } from 'react-icons/fi';
import { isDisplayableImageMime, type ToolResultImage } from '../../lib/store';
import { api } from '../../lib/api';
import { font, radius, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { ImageMessage } from '../chat/ImageMessage';

type Source = { kind: 'ready'; src: string } | { kind: 'loading' } | { kind: 'unavailable'; why: string };

const attachmentKey = (img: ToolResultImage) =>
  img.attachment ? `${img.attachment.sessionId}/${img.attachment.attachmentId}` : '';

/** Object URLs for every attachment-backed image, keyed by `session/attachment`. */
function useAttachmentUrls(images: ToolResultImage[]): Record<string, string | 'failed'> {
  const [urls, setUrls] = useState<Record<string, string | 'failed'>>({});
  // A stable string so a re-render with an equal list does not refetch.
  const key = images.map(attachmentKey).filter(Boolean).join('|');
  useEffect(() => {
    if (!key) return;
    let live = true;
    const created: string[] = [];
    for (const img of images) {
      const ref = img.attachment;
      if (!ref) continue;
      const k = attachmentKey(img);
      api.fetchAttachmentBlob(ref.sessionId, ref.attachmentId)
        .then((blob) => {
          if (!live) return;
          // The served type decides, and it must be a raster image: never
          // turn whatever the route returned (svg, html) into an image URL.
          const type = blob.type || img.mimeType;
          if (!isDisplayableImageMime(type)) {
            setUrls(prev => ({ ...prev, [k]: 'failed' }));
            return;
          }
          const typed = blob.type ? blob : new Blob([blob], { type });
          const url = URL.createObjectURL(typed);
          created.push(url);
          setUrls(prev => ({ ...prev, [k]: url }));
        })
        .catch(() => { if (live) setUrls(prev => ({ ...prev, [k]: 'failed' })); });
    }
    return () => {
      live = false;
      for (const url of created) URL.revokeObjectURL(url);
      // Never render a URL that was just revoked while the next set loads.
      setUrls({});
    };
    // `images` is read through `key`: only a change of attachments refetches.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key]);
  return urls;
}

export function sourceFor(img: ToolResultImage, urls: Record<string, string | 'failed'>): Source {
  if (img.tooLarge) return { kind: 'unavailable', why: 'Image too large to show here' };
  if (img.attachment) {
    const url = urls[attachmentKey(img)];
    if (url === undefined) return { kind: 'loading' };
    if (url === 'failed') return { kind: 'unavailable', why: 'Image unavailable' };
    return { kind: 'ready', src: url };
  }
  if (img.data) return { kind: 'ready', src: `data:${img.mimeType};base64,${img.data}` };
  return { kind: 'unavailable', why: 'Image unavailable' };
}

export function ToolResultImages({ images, alt }: { images: ToolResultImage[]; alt: string }) {
  const { colors } = useTheme();
  const urls = useAttachmentUrls(images);
  if (images.length === 0) return null;
  const sources = images.map(img => sourceFor(img, urls));
  const gallery = sources.flatMap(s => (s.kind === 'ready' ? [s.src] : []));
  const note = {
    display: 'flex', alignItems: 'center', gap: space.sm,
    padding: `${space.sm}px ${space.md}px`, borderRadius: radius.md,
    background: colors.surfaceHi, border: `1px solid ${colors.border}`,
    color: colors.textMuted, fontFamily: font.body, fontSize: textSize.caption,
  } as const;
  return (
    <div className="flex flex-wrap" style={{ gap: space.sm, padding: `0 ${space.lg}px ${space.md}px` }}>
      {sources.map((s, i) => {
        if (s.kind === 'ready') {
          return <ImageMessage key={`img-${i}`} src={s.src} alt={alt} allImages={gallery} />;
        }
        if (s.kind === 'loading') {
          return (
            <div key={`img-${i}`} role="status" aria-label="Loading image" style={note}>
              <FiImage size={14} style={{ flexShrink: 0 }} /> Loading image…
            </div>
          );
        }
        return (
          <div key={`img-${i}`} role="status" style={note}>
            <FiImage size={14} style={{ flexShrink: 0 }} /> {s.why}
          </div>
        );
      })}
    </div>
  );
}
