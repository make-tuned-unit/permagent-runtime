/**
 * The event detail popover: title, when, where, calendar, attendees and a way
 * into Calendar.app. Portalled to <body> and positioned from the clicked
 * element, because the Dashboard cell it would otherwise live in clips
 * (`overflow: hidden`) and a card scrolls.
 *
 * Closes on Escape, on a press outside, when focus leaves it, and on the Close
 * button; focus goes back to the element that opened it.
 */

import { useMemo, type CSSProperties } from 'react';
import { FiX } from 'react-icons/fi';
import { font, radius, space, textSize } from '../../../../styles/tokens';
import { useTheme } from '../../../../styles/useTheme';
import { Button } from '../../../common/Button';
import { IconButton } from '../../../common/IconButton';
import { Popover } from '../../../common/Popover';
import { Tooltip } from '../../../common/Tooltip';
import { calendarColor, whenLabel, type CalEvent } from './calendarModel';

const POPOVER_W = 300;

/** http(s) links go to the system browser; anything else is not opened. */
export async function openExternal(url: string): Promise<boolean> {
  if (!/^https?:\/\//i.test(url)) return false;
  try {
    const { open } = await import('@tauri-apps/plugin-shell');
    await open(url);
  } catch {
    window.open(url, '_blank', 'noopener,noreferrer');
  }
  return true;
}

/** Bring Calendar.app forward (desktop shell only; resolves false elsewhere). */
export async function openCalendarApp(): Promise<boolean> {
  if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) return false;
  try {
    const { invoke } = await import('@tauri-apps/api/core');
    await invoke('open_calendar_app');
    return true;
  } catch {
    return false;
  }
}

export function EventPopover({ event, anchor, onClose }: {
  event: CalEvent; anchor: HTMLElement; onClose: () => void;
}) {
  const { colors } = useTheme();
  // Popover positions from, and returns focus to, a ref; the card hands us
  // the clicked element itself.
  const anchorRef = useMemo(() => ({ current: anchor }), [anchor]);
  const hue = calendarColor(event.calendar, colors);
  const inDesktop = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

  const row = (label: string, value: string) => (
    <div style={{ display: 'flex', gap: space.lg, fontFamily: font.body, fontSize: textSize.caption, lineHeight: 1.4 }}>
      {/* On the panel glass: the on-glass secondary ink (textDim is not AA there). */}
      <span style={{ width: 64, flexShrink: 0, color: colors.textMutedOnGlass }}>{label}</span>
      <span style={{ color: colors.text, minWidth: 0, overflowWrap: 'anywhere' }}>{value}</span>
    </div>
  );
  const linkBtn = {
    '--pa-btn-bg': 'transparent', '--pa-btn-fg': colors.accentText, '--pa-btn-border': colors.border,
    '--pa-btn-bg-hover': colors.cyanSoft, '--pa-btn-fg-hover': colors.accentText, '--pa-btn-border-hover': colors.cyan,
    '--pa-btn-bg-active': colors.cyanGlow, fontFamily: font.body,
  } as CSSProperties;

  // C2: on the Popover primitive — portalled panel glass at z.popover,
  // shape.popover, the snappy morph in from the anchor's side; Escape (top
  // layer only), outside press and focus leaving close it, and focus moves
  // to its first control. It was an opaque surfaceHi box with a cyan
  // borderHi border, radius.lg, its own listeners and no entrance. The card
  // unmounts it on close (its tests pin immediate removal), so the exit
  // animation does not play here.
  return (
    <Popover
      open
      onClose={onClose}
      anchorRef={anchorRef}
      label={event.title}
      minWidth={POPOVER_W}
      // R2-L: open on the panel (named by the event title), not on Close —
      // focusing Close first popped its tooltip on every open.
      initialFocus="panel"
      data-testid="calendar-popover"
    >
      <div style={{
        width: POPOVER_W - 2 * space.md, boxSizing: 'border-box', padding: space.md,
        display: 'flex', flexDirection: 'column', gap: space.md,
      }}>
        <div style={{ display: 'flex', alignItems: 'flex-start', gap: space.lg }}>
          <span aria-hidden style={{ width: 4, alignSelf: 'stretch', borderRadius: radius.pill, background: hue, flexShrink: 0 }} />
          <div style={{ flex: 1, minWidth: 0, fontFamily: font.display, fontSize: textSize.body, fontWeight: 600,
            color: colors.text, overflowWrap: 'anywhere', lineHeight: 1.3 }}>{event.title}</div>
          <Tooltip content="Close" shortcut="Esc">
            <IconButton colors={colors} size="regular" type="button" label="Close" onClick={onClose} flashSuccess={false}>
              <FiX size={14} />
            </IconButton>
          </Tooltip>
        </div>
        {row('When', whenLabel(event))}
        {event.location && row('Where', event.location)}
        {event.calendar && row('Calendar', event.calendar)}
        {event.attendees > 0 && row('Attendees', `${event.attendees} ${event.attendees === 1 ? 'person' : 'people'}`)}
        <div style={{ display: 'flex', gap: space.md, flexWrap: 'wrap', marginTop: space.xs }}>
          {event.url && /^https?:\/\//i.test(event.url) && (
            <Button colors={colors} type="button" size="regular" style={linkBtn} flashSuccess={false}
              onClick={() => openExternal(event.url as string)}>Open link</Button>
          )}
          {inDesktop && event.source === 'eventkit' && (
            <Button colors={colors} type="button" size="regular" style={linkBtn} flashSuccess={false}
              onClick={() => openCalendarApp()}>Open in Calendar</Button>
          )}
        </div>
      </div>
    </Popover>
  );
}
