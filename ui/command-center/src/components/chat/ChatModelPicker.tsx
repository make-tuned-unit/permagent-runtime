import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties } from 'react';
import { createPortal } from 'react-dom';
import { FiCheck, FiChevronDown } from 'react-icons/fi';
import { font, radius, space, type as typeScale } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { useGlass } from '../common/Glass';
import { SearchField } from '../common/Field';
import { listenOutsideClick } from '../../lib/outsideClick';
import { buildChatModelList, type ChatModelRow } from '../../lib/chatModelRows';
import type { ProviderInfo } from '../../lib/store';

const TRIGGER_HEIGHT = 26;
const PANEL_WIDTH = 380;

type Props = {
  providers: ProviderInfo[];
  active: { provider: string | null; model: string | null };
  onSelect: (row: ChatModelRow) => void;
  'aria-label'?: string;
};

/**
 * Chat model chooser: one flat listbox, one row per model, grouped by vendor.
 * Raw ids and provider ids are never shown. Keyboard: ArrowUp/Down move through
 * the options from the search field, Home/End jump, Enter picks, Esc closes.
 */
export function ChatModelPicker({ providers, active, onSelect, 'aria-label': ariaLabel }: Props) {
  const { colors } = useTheme();
  const glass = useGlass('glassHi');
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState('');
  const [cursor, setCursor] = useState(0);
  const [pos, setPos] = useState<{ left: number; top?: number; bottom?: number; maxHeight: number } | null>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const panelRef = useRef<HTMLDivElement>(null);

  const list = useMemo(() => buildChatModelList(providers, active, query), [providers, active, query]);
  // Options in visual order: the pinned "In use" row first, then each group.
  const options = useMemo(() => {
    const rows: ChatModelRow[] = [];
    if (list.inUse && !query.trim()) rows.push(list.inUse);
    for (const g of list.groups) rows.push(...g.rows);
    return rows;
  }, [list, query]);

  const place = useCallback(() => {
    const el = triggerRef.current;
    if (!el) return;
    const r = el.getBoundingClientRect();
    const left = Math.min(Math.max(8, r.right - PANEL_WIDTH), window.innerWidth - PANEL_WIDTH - 8);
    const below = window.innerHeight - r.bottom - 14;
    const above = r.top - 14;
    setPos(below >= Math.min(260, above) || below >= above
      ? { left, top: r.bottom + 6, maxHeight: below }
      : { left, bottom: window.innerHeight - r.top + 6, maxHeight: above });
  }, []);

  useLayoutEffect(() => {
    if (!open) return;
    place();
    window.addEventListener('resize', place);
    window.addEventListener('scroll', place, true);
    return () => {
      window.removeEventListener('resize', place);
      window.removeEventListener('scroll', place, true);
    };
  }, [open, place]);

  const close = useCallback((refocus: boolean) => {
    setOpen(false);
    setQuery('');
    if (refocus) triggerRef.current?.focus();
  }, []);

  useEffect(() => {
    if (!open) return;
    return listenOutsideClick(
      t => Boolean(triggerRef.current?.contains(t) || panelRef.current?.contains(t)),
      () => close(false),
    );
  }, [open, close]);

  // Start on the model in use; keep the cursor in range as the list filters.
  useEffect(() => {
    if (!open) return;
    const at = options.findIndex(r => r.providerName === active.provider && r.model === active.model);
    setCursor(at >= 0 ? at : 0);
  }, [open, query]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => {
    if (!open) return;
    panelRef.current?.querySelector('[aria-selected="true"][data-cursor="true"]')?.scrollIntoView?.({ block: 'nearest' });
  }, [open, cursor]);

  const choose = (row: ChatModelRow) => {
    close(true);
    onSelect(row);
  };

  const onKeyDown = (e: React.KeyboardEvent) => {
    const last = options.length - 1;
    if (e.key === 'ArrowDown') { e.preventDefault(); setCursor(c => Math.min(last, c + 1)); }
    else if (e.key === 'ArrowUp') { e.preventDefault(); setCursor(c => Math.max(0, c - 1)); }
    else if (e.key === 'Home') { e.preventDefault(); setCursor(0); }
    else if (e.key === 'End') { e.preventDefault(); setCursor(Math.max(0, last)); }
    else if (e.key === 'Enter') { e.preventDefault(); const row = options[cursor]; if (row) choose(row); }
    else if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); close(true); }
  };

  const current = list.inUse;
  const triggerName = current?.label ?? 'Choose a model';
  const triggerVendor = current ? `${current.vendorLabel}${current.custom ? ' · custom endpoint' : ''}` : '';
  const optionId = (i: number) => `chat-model-option-${i}`;

  const renderRow = (row: ChatModelRow, i: number, keyPrefix: string) => {
    const selected = row.providerName === active.provider && row.model === active.model;
    const isCursor = i === cursor;
    return <div
      key={`${keyPrefix}${row.key}`}
      id={optionId(i)}
      role="option"
      aria-selected={selected}
      data-cursor={isCursor ? 'true' : undefined}
      title={row.model}
      onMouseEnter={() => setCursor(i)}
      onClick={() => choose(row)}
      className="flex items-center justify-between gap-3 cursor-pointer"
      style={{
        minHeight: 44,
        padding: `${space.sm}px ${space.lg}px`,
        background: isCursor ? colors.surfaceHi : 'transparent',
        color: selected ? colors.accentText : colors.text,
        fontFamily: font.body,
      }}
    >
      <span className="min-w-0 flex flex-col">
        <span className="truncate" style={typeScale.caption}>
          {row.label}
          {row.custom && <span style={{ ...typeScale.micro, color: colors.textDim, marginLeft: space.sm }}>Custom endpoint</span>}
        </span>
        <span className="truncate" style={{ ...typeScale.micro, color: colors.textDim }}>{row.detail}</span>
      </span>
      {selected && <FiCheck size={13} aria-hidden />}
    </div>;
  };

  let index = 0;
  const showPinned = Boolean(list.inUse) && !query.trim();

  return <>
    <button
      ref={triggerRef}
      type="button"
      aria-haspopup="listbox"
      aria-expanded={open}
      aria-label={ariaLabel ?? 'Choose chat model'}
      onClick={() => (open ? close(false) : setOpen(true))}
      className="pa-btn"
      style={{
        '--pa-btn-fg': colors.text,
        '--pa-btn-bg': 'transparent',
        '--pa-btn-bg-hover': colors.surfaceHi,
        '--pa-btn-border': colors.border,
        '--pa-btn-pad': `0 ${space.lg}px`,
        '--pa-btn-radius': `${radius.md}px`,
        justifyContent: 'space-between',
        gap: space.md,
        height: TRIGGER_HEIGHT,
        minHeight: 0,
      } as CSSProperties}
    >
      <span className="truncate text-left flex items-baseline gap-2 min-w-0">
        <span className="truncate" style={{ ...typeScale.caption, fontFamily: font.body }}>{triggerName}</span>
        {triggerVendor && <span className="truncate shrink-0" style={{ ...typeScale.micro, fontFamily: font.body, color: colors.textDim }}>{triggerVendor}</span>}
      </span>
      <FiChevronDown size={13} className={open ? 'rotate-180' : ''} style={{ color: colors.textDim }} />
    </button>

    {open && pos && createPortal(<div
      ref={panelRef}
      role="dialog"
      aria-label="Choose chat model"
      onKeyDown={onKeyDown}
      style={{
        ...glass,
        position: 'fixed',
        left: pos.left,
        top: pos.top,
        bottom: pos.bottom,
        width: PANEL_WIDTH,
        maxHeight: pos.maxHeight,
        display: 'flex',
        flexDirection: 'column',
        zIndex: 1000,
        overflow: 'hidden',
        border: `1px solid ${colors.border}`,
        borderRadius: radius.lg,
      }}
    >
      <SearchField
        autoFocus
        value={query}
        onChange={e => setQuery(e.target.value)}
        placeholder="Search models"
        role="combobox"
        aria-expanded
        aria-controls="chat-model-listbox"
        aria-activedescendant={options.length ? optionId(cursor) : undefined}
        aria-label="Search models"
        style={{ margin: space.md, flexShrink: 0 }}
      />
      <div style={{ ...typeScale.micro, color: colors.textDim, padding: `0 ${space.lg}px ${space.sm}px` }}>
        Applies from your next message. New chats and your phone use it too.
      </div>

      <div id="chat-model-listbox" role="listbox" aria-label="Models" className="overflow-y-auto" style={{ flex: 1, minHeight: 0 }}>
        {showPinned && <div role="group" aria-label="In use">
          <div style={{ ...typeScale.micro, color: colors.textDim, padding: `${space.sm}px ${space.lg}px 0`, textTransform: 'uppercase', letterSpacing: 0.4 }}>In use</div>
          {renderRow(list.inUse!, index++, 'pin:')}
        </div>}
        {list.groups.map(g => <div key={g.vendor} role="group" aria-label={g.label}>
          <div style={{ ...typeScale.micro, color: colors.textDim, padding: `${space.md}px ${space.lg}px 0`, textTransform: 'uppercase', letterSpacing: 0.4 }}>{g.label}</div>
          {g.rows.map(r => renderRow(r, index++, 'row:'))}
        </div>)}
        {options.length === 0 && <div role="status" style={{ ...typeScale.caption, color: colors.textDim, padding: space.lg }}>
          {query.trim() ? `No models match "${query.trim()}".` : 'No models are available yet.'}
        </div>}
        {list.unavailable.length > 0 && !query.trim() && <div role="group" aria-label="Not available" style={{ borderTop: `1px solid ${colors.border}`, marginTop: space.md }}>
          <div style={{ ...typeScale.micro, color: colors.textDim, padding: `${space.md}px ${space.lg}px 0`, textTransform: 'uppercase', letterSpacing: 0.4 }}>Not available</div>
          {list.unavailable.map(u => <div key={u.name} style={{ padding: `${space.sm}px ${space.lg}px`, ...typeScale.micro, color: colors.textDim }}>
            <span style={{ color: colors.text }}>{u.label}</span> {'·'} {u.reason}
          </div>)}
        </div>}
      </div>
    </div>, document.body)}
  </>;
}
