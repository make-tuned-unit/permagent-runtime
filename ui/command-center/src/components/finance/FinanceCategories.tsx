/**
 * Household categories as summaries that open into their evidence (live
 * containers, Phase 3, 2026-11-24).
 *
 * Each chip says how big the category is: its amount, its share of ALL spend
 * in the window, and a bar of that share. Opening a chip shows the imported
 * lines behind it, in place: the layout is measured and the neighbours glide by
 * transform (useFlipDisclosure), never an animated height. What the evidence
 * can and cannot show is said in words: the total covers every statement in
 * the window, the lines below are the recent ones the hub returned.
 */
import type { CSSProperties } from 'react';
import type { ThemeColors } from '../../styles/tokens';
import { font, radius, space, tabularNums, type, duration, ease } from '../../styles/tokens';
import { ChangedValue } from '../common/ChangedValue';
import { SolidPlane } from '../common/SolidPlane';
import { AskAriaButton } from '../common/AskAriaButton';

export interface CategoryAmount { category: string; amount: number }
export interface CategoryLine { id: string; date: string; payee: string; amount: number; category: string }

/** Share of the whole, 0..1; 0 when there is nothing to divide by. */
export function shareOf(amount: number, total: number): number {
  return total > 0 && amount > 0 ? Math.min(1, amount / total) : 0;
}

export function pctLabel(share: number): string {
  const p = share * 100;
  return p > 0 && p < 1 ? '<1%' : `${Math.round(p)}%`;
}

export function CategoryBreakdown({
  categories, recent, daysUsed, open, onToggle, colors, fmt, signed,
}: {
  categories: readonly CategoryAmount[];
  recent: readonly CategoryLine[];
  daysUsed: number;
  open: string | null;
  onToggle: (category: string) => void;
  colors: ThemeColors;
  fmt: (n: number) => string;
  signed: (n: number) => string;
}) {
  const total = categories.reduce((s, c) => s + (c.amount > 0 ? c.amount : 0), 0);
  const ranked = [...categories].sort((a, b) => b.amount - a.amount).slice(0, 6);
  const current = open ? ranked.find(c => c.category === open) ?? null : null;
  const lines = current ? recent.filter(t => t.category === current.category) : [];
  return (
    <div data-testid="finance-categories" style={{ display: 'flex', flexDirection: 'column', gap: space.lg }}>
      <div data-flip style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fit, minmax(150px, 1fr))', gap: space.lg }}>
        {ranked.map(c => {
          const share = shareOf(c.amount, total);
          const on = open === c.category;
          return (
            <button
              key={c.category}
              type="button"
              data-pa-card=""
              data-testid={`finance-category-${c.category}`}
              aria-expanded={on}
              data-selected={on ? 'true' : undefined}
              aria-controls="finance-category-evidence"
              aria-label={`${c.category}: ${fmt(c.amount)}, ${pctLabel(share)} of spend. ${on ? 'Hide' : 'Show'} the lines behind it`}
              onClick={() => onToggle(c.category)}
              className="pa-btn pa-btn--composite pa-pressable"
              style={{
                textAlign: 'left', cursor: 'pointer', font: 'inherit', color: colors.text,
                padding: `${space.lg}px ${space.xl}px`, borderRadius: radius.lg, minWidth: 0,
                // Selected reads in every theme: a stronger fill plus a 2px ring in the
                // accent's text-grade ink (silver's pale cyan fill alone was invisible).
                '--pa-sel-fill': colors.fillActive,
                background: on ? colors.fillActive : colors.surface,
                border: `1px solid ${on ? colors.accentText : colors.border}`,
                boxShadow: on ? `inset 0 0 0 1px ${colors.accentText}` : undefined,
                display: 'flex', flexDirection: 'column', alignItems: 'stretch', justifyContent: 'flex-start', gap: space.sm,
              } as CSSProperties}
            >
              <span style={{ ...type.label, color: colors.textMuted, textAlign: 'left' }}>{c.category}</span>
              <span style={{ display: 'flex', alignItems: 'baseline', justifyContent: 'space-between', gap: space.md }}>
                <ChangedValue text={fmt(c.amount)} style={{ ...type.body, fontFamily: font.display, fontWeight: 600, ...tabularNums }} />
                <span style={{ ...type.caption, color: colors.textMuted, ...tabularNums }}>{pctLabel(share)}</span>
              </span>
              <span aria-hidden style={{ display: 'block', width: '100%', height: 4, borderRadius: radius.pill, background: colors.fillSubtle, overflow: 'hidden' }}>
                <span data-testid="category-bar" style={{
                  display: 'block', height: '100%', width: '100%', background: colors.cyan, borderRadius: radius.pill,
                  transformOrigin: 'left center', transform: `scaleX(${share})`,
                  transition: `transform ${duration.smooth}ms ${ease.smooth}`,
                }} />
              </span>
            </button>
          );
        })}
      </div>
      {current && (
        <div id="finance-category-evidence" data-flip data-flip-reveal data-testid="finance-category-evidence">
          <SolidPlane tone="surface" padding={space.xxl}>
            <div style={{ ...type.label, color: colors.textMuted }}>
              {current.category} · {lines.length} recent {lines.length === 1 ? 'line' : 'lines'}
            </div>
            {lines.length > 0 ? (
              <div style={{ marginTop: space.md, display: 'grid', gap: space.sm }}>
                {lines.slice(0, 8).map(t => (
                  <div key={t.id} style={{ display: 'flex', gap: space.lg, ...type.small, minWidth: 0 }}>
                    <span style={{ color: colors.textMuted, ...tabularNums, flexShrink: 0 }}>{t.date}</span>
                    <span style={{ flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{t.payee}</span>
                    <span style={{ ...tabularNums, flexShrink: 0 }}>{signed(t.amount)}</span>
                  </div>
                ))}
                {lines.length > 8 && <div style={{ ...type.caption, color: colors.textMuted }}>{lines.length - 8} more are in the table below.</div>}
              </div>
            ) : (
              <p style={{ ...type.caption, color: colors.textMuted, margin: `${space.md}px 0 0` }}>
                None of the recent lines the hub returned are in this category. The amount above still counts every statement in the window.
              </p>
            )}
            <p style={{ ...type.caption, color: colors.textMuted, margin: `${space.lg}px 0 0` }}>
              The amount covers {daysUsed} {daysUsed === 1 ? 'day' : 'days'} of statements; the lines are the recent ones the hub returned.
            </p>
            <div style={{ marginTop: space.lg }}>
              <AskAriaButton
                subject={current.category}
                question={`Look at my ${current.category} spending: ${fmt(current.amount)} over ${daysUsed} days of statements, ${pctLabel(shareOf(current.amount, total))} of the total. What stands out, and is anything here worth changing?`}
              />
            </div>
          </SolidPlane>
        </div>
      )}
    </div>
  );
}
