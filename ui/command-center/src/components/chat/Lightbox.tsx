import { useEffect, useRef, useState, useCallback, type CSSProperties } from 'react';
import { FiX, FiChevronLeft, FiChevronRight } from 'react-icons/fi';
import { alpha, color, control, duration, icon, z } from '../../styles/tokens';
import { slideClass, type SlideDirection } from '../../lib/motion';
import { useTheme } from '../../styles/useTheme';
import { IconButton } from '../common/IconButton';

interface LightboxProps {
  images: string[];
  startIndex: number;
  onClose: () => void;
}

/** The lightbox floats over its own black scrim, so its controls are white
 *  regardless of theme — the palette below is deliberately not tokenised. */
const overlayBtn: CSSProperties = {
  '--pa-btn-fg': 'rgba(255,255,255,0.7)',
  '--pa-btn-fg-hover': '#FFFFFF',
  '--pa-btn-bg-hover': 'transparent',
  '--pa-btn-bg-active': 'transparent',
  zIndex: z.raised,
} as CSSProperties;

/** R2-L: previous / next are the viewer's main targets — the xl control box
 *  (36px round), not the 28px large one. */
const navBtn = (): CSSProperties => ({
  ...overlayBtn,
  width: control.extraLarge.height,
  height: control.extraLarge.height,
} as CSSProperties);

/** C3: the media scrim from tokens — the dark palette's deepest ground at
 *  80%, the same in every theme because the controls on it are white (see
 *  above). Was a Tailwind black/80 scrim with the small (4px) backdrop blur
 *  class at layer 50: the full-window blur is gone (an 80% scrim hides what
 *  it would blur, and a
 *  window-sized backdrop-filter is the most expensive kind — spec §5.5);
 *  the layer is the modal one. */
const scrim: CSSProperties = {
  zIndex: z.modal,
  background: alpha(color.bgDeeper, 0.8),
  // R2-L: the scrim is dark in every theme, so the focus ring on its white
  // controls is white too (the theme ring on silver is a dark teal at 80%).
  '--pa-focus-ring': '#FFFFFF',
} as CSSProperties;

export function Lightbox({ images, startIndex, onClose: onClosed }: LightboxProps) {
  const { colors, reduceMotion } = useTheme();
  // Rule 1: it leaves with the scrim fade (`pa-scrim-out`, --pa-dur-base)
  // instead of vanishing; `onClosed` fires when that has played.
  const [leaving, setLeaving] = useState(false);
  const closeTimer = useRef<ReturnType<typeof setTimeout>>();
  const onClose = useCallback(() => {
    if (leaving) return;
    if (reduceMotion) { onClosed(); return; }
    setLeaving(true);
    closeTimer.current = setTimeout(onClosed, duration.base);
  }, [leaving, reduceMotion, onClosed]);
  useEffect(() => () => clearTimeout(closeTimer.current), []);
  const [index, setIndex] = useState(startIndex);
  const multi = images.length > 1;

  // Rule 4: the image slides in from the side you are travelling toward, even
  // where the strip wraps (last -> first is still "next"). Null until the
  // first step, so opening the viewer does not slide.
  const [travel, setTravel] = useState<SlideDirection | null>(null);
  const prev = useCallback(() => { setTravel('back'); setIndex(i => (i > 0 ? i - 1 : images.length - 1)); }, [images.length]);
  const next = useCallback(() => { setTravel('forward'); setIndex(i => (i < images.length - 1 ? i + 1 : 0)); }, [images.length]);

  useEffect(() => {
    const handler = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
      if (e.key === 'ArrowLeft') prev();
      if (e.key === 'ArrowRight') next();
    };
    window.addEventListener('keydown', handler);
    return () => window.removeEventListener('keydown', handler);
  }, [onClose, prev, next]);

  return (
    <div
      className={`${leaving ? 'pa-scrim-out' : 'pa-scrim-in'} fixed inset-0 flex items-center justify-center`}
      style={scrim}
      onClick={onClose}
    >
      <IconButton
        colors={colors}
        onClick={onClose}
        label="Close image viewer"
        className="absolute top-4 right-4"
        style={overlayBtn}
      >
        <FiX size={icon.lg} />
      </IconButton>

      {multi && (
        <>
          <IconButton
            colors={colors}
            onClick={(e) => { e.stopPropagation(); prev(); }}
            label="Previous image"
            className="absolute left-4"
            style={navBtn()}
          >
            <FiChevronLeft size={icon.lg} />
          </IconButton>
          <IconButton
            colors={colors}
            onClick={(e) => { e.stopPropagation(); next(); }}
            label="Next image"
            className="absolute right-4"
            style={navBtn()}
          >
            <FiChevronRight size={icon.lg} />
          </IconButton>
        </>
      )}

      <img
        key={index}
        src={images[index]}
        referrerPolicy="no-referrer"
        alt=""
        className={`${travel ? slideClass(travel) + ' ' : ''}max-h-[90vh] max-w-[90vw] object-contain rounded-lg shadow-2xl`}
        onClick={(e) => e.stopPropagation()}
      />

      {multi && (
        <div className="absolute bottom-4 text-white/50 text-sm font-mono">
          {index + 1} / {images.length}
        </div>
      )}
    </div>
  );
}
