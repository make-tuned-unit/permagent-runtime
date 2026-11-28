/**
 * Finance — money board.
 *
 * Cards match the rest of the app (Projects Panel: veil, hairline, uppercase
 * 11px title). Polybot and Picker stay off until the user turns them on.
 * Holdings, household, watchlist, and notes are the default surface.
 */

import { Fragment, createContext, useCallback, useContext, useEffect, useRef, useState } from 'react';
import type { CSSProperties, FormEvent, ReactNode } from 'react';
import { concentric, duration, ease, font, inkOnTrim, radius, space, tabularNums, type, textSize, pageInset } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { getOnGlassColors } from '../../styles/tokens';
import type { ThemeColors } from '../../styles/tokens';
import { api, apiFetch, uploadFinanceStatement } from '../../lib/api';
import { ViewHeader } from '../common/ViewHeader';
import { AsOf } from '../common/AsOf';
import { Button, SUCCESS_FLASH_MS } from '../common/Button';
import { Chip } from '../common/Chip';
import { Select, TextArea, TextField } from '../common/Field';
import { JobProgress } from '../common/JobProgress';
import { useLongRunningJob, pollingRunner, type LongRunningJob } from '../../hooks/useLongRunningJob';
import { useCommandCenter } from '../../lib/store';
import { useWorkspaceVisible } from '../../lib/workspaceVisibility';
import { usePollWhenVisible } from '../../lib/usePollWhenVisible';
import { consumeNavigationRequest, useAppNavigationRequests } from '../../lib/appNavigationRequests';
import { GLOSSARY } from '../../lib/vocabulary';
import { AGENT_TRIM } from '../world/shared/palette';
import { PolybotKeys } from './PolybotKeys';
import { FundamentalsKey } from './FundamentalsKey';
import {
  BASE_CURRENCY,
  DISPLAY_CURRENCIES,
  USD_MONEY,
  currencyLabel,
  makeMoney,
  rateLine,
  type Money,
} from './money';
import {
  FX_STALE_AFTER_MS,
  useDisplayCurrency,
  useFxRates,
  type FxStatus,
} from './displayCurrency';
import {
  PICKER_DISCLAIMER,
  PICKER_ENABLED_KEY,
  PICKER_UNIVERSE_KEY,
  PICKS_PREVIEW,
  POLYBOT_DISCLAIMER,
  POLYBOT_ENABLED_KEY,
  parseUniverse,
  appendUniverse,
  loopTagLabel,
  loopTagTitle,
  pickIsApproved,
  sortPicks,
} from './financeLabs';

import { Tooltip } from '../common/Tooltip';
import { classifyQuoteError, unknownSymbolHint } from './quoteError';
import { Expand } from '../common/Expand';
import { GlassView } from '../common/GlassView';
import { SolidPlane } from '../common/SolidPlane';
import { Slab } from '../common/Slab';
import { cardAttrs, cardSurface } from '../common/Card';
import { FiUploadCloud } from 'react-icons/fi';
import { HeroStat } from './FinanceHero';
import { ChangedValue } from '../common/ChangedValue';
import { useEnteringIds } from '../common/useEnteringIds';
import { useFlipDisclosure } from '../common/useFlipDisclosure';
import { AskAriaButton } from '../common/AskAriaButton';
import { CategoryBreakdown } from './FinanceCategories';

/** Keep each selected area readable at the width left by docked panels. */
const FINANCE_CSS = `
.pa-fin-scroll { container-type: inline-size; }
.pa-fin-layout { max-width: 1120px; margin: 0 auto; width: 100%; }
`;

function ensureFinanceStyles(): void {
  if (typeof document === 'undefined') return;
  if (document.getElementById('pa-finance-view')) return;
  const el = document.createElement('style');
  el.id = 'pa-finance-view';
  el.textContent = FINANCE_CSS;
  document.head.appendChild(el);
}
ensureFinanceStyles();

interface Quote {
  symbol: string;
  name?: string | null;
  currency?: string | null;
  price?: number | null;
  change?: number | null;
  changePercent?: number | null;
  dayHigh?: number | null;
  dayLow?: number | null;
  fiftyTwoWeekHigh?: number | null;
  fiftyTwoWeekLow?: number | null;
  volume?: number | null;
  quotedAt?: string | null;
  marketClosed: boolean;
}

interface WatchlistRow {
  id: string;
  symbol: string;
  label?: string | null;
  notes?: string | null;
  quote?: Quote | null;
  quoteError?: string | null;
}

interface FinanceNote {
  id: string;
  title: string;
  body: string;
  symbol?: string | null;
  createdAt: string;
  updatedAt: string;
}

interface Position {
  id: string;
  symbol: string;
  companyName: string;
  entryDate: string;
  entryPrice: number;
  shares: number;
  exitDate?: string | null;
  exitPrice?: number | null;
  notes?: string | null;
}

interface PickerStatus {
  reachable: boolean;
  baseUrl: string;
  scanInProgress: boolean;
  scanDate?: string | null;
  results?: number | null;
  detail?: string | null;
}

interface PolybotStatus {
  found: boolean;
  root?: string | null;
  running?: boolean;
  pid?: number | null;
  paused: boolean;
  credentialsReady?: boolean;
  credentialsPath?: string | null;
  scanRequested?: boolean;
  quietHours?: boolean;
  currentBalance?: number | null;
  realizedPnl?: number | null;
  openExposure?: number | null;
  tradeCount?: number | null;
  lastUpdated?: string | null;
  asOf?: string | null;
  staleDays?: number | null;
  stale: boolean;
  detail?: string | null;
}

interface HoldingRow {
  id: string;
  symbol: string;
  companyName: string;
  entryDate: string;
  entryPrice: number;
  shares: number;
  exitDate?: string | null;
  exitPrice?: number | null;
  notes?: string | null;
  source: string;
  quote?: Quote | null;
  quoteError?: string | null;
  last?: number | null;
  unrealized?: number | null;
  unrealizedPct?: number | null;
  realized?: number | null;
  rsi?: number | null;
  sellSignal?: boolean;
  overboughtSigns?: string[];
}

interface HoldingsView {
  source: string;
  openCount: number;
  netUnrealized: number;
  netRealized: number;
  netPnl: number;
  trend?: number[];
  rows: HoldingRow[];
}

interface LoopGate {
  icir?: number | null;
  icMean?: number | null;
  halfLifeDays?: number | null;
  oosIcir?: number | null;
  passed: boolean;
  kills: string[];
  batchSize: number;
}

interface FundamentalsView {
  available: boolean;
  summary?: string | null;
  error?: string | null;
}

interface ValidatedPick {
  ticker: string;
  companyName?: string | null;
  rank?: number | null;
  score?: number | null;
  tier?: string | null;
  pickerRsi?: number | null;
  pickerPrice?: number | null;
  confidence?: number | null;
  buyWindow?: string | null;
  reason?: string | null;
  quote?: Quote | null;
  quoteError?: string | null;
  priceMismatch: boolean;
  fundamentals: FundamentalsView;
  loop?: LoopGate | null;
}

interface SellSignal {
  symbol: string;
  rsi?: number | null;
  rsiThreshold: number;
  signs: string[];
  summary: string;
}

interface Transaction {
  id: string;
  date: string;
  amount: number;
  payee: string;
  category: string;
  account?: string | null;
  sourceFile?: string | null;
  createdAt: string;
}

interface CategorySpend {
  category: string;
  amount: number;
}

interface Recurring {
  payee: string;
  typicalAmount: number;
  count: number;
}

interface TradeDraft {
  ticker: string;
  company: string;
  date: string;
  price: string;
  shares: string;
  notes: string;
  exitDate: string;
  exitPrice: string;
  editingId: string | null;
  source: string | null;
}

function emptyDraft(): TradeDraft {
  return {
    ticker: '',
    company: '',
    date: '',
    price: '',
    shares: '',
    notes: '',
    exitDate: '',
    exitPrice: '',
    editingId: null,
    source: null,
  };
}

function todayIso(): string {
  return new Date().toISOString().slice(0, 10);
}

function draftFromRow(row: HoldingRow): TradeDraft {
  return {
    ticker: row.symbol,
    company: row.companyName || row.symbol,
    date: row.entryDate,
    price: String(row.entryPrice),
    shares: String(row.shares),
    notes: row.notes ?? '',
    exitDate: row.exitDate ?? '',
    exitPrice: row.exitPrice != null ? String(row.exitPrice) : '',
    editingId: row.id,
    source: row.source,
  };
}

function tradePayload(draft: TradeDraft) {
  const exitDate = draft.exitDate.trim();
  const exitPrice = draft.exitPrice.trim();
  return {
    symbol: draft.ticker,
    companyName: draft.company.trim() || draft.ticker,
    entryDate: draft.date,
    entryPrice: Number(draft.price),
    shares: Number(draft.shares),
    notes: draft.notes.trim() || undefined,
    exitDate: exitDate || undefined,
    exitPrice: exitPrice ? Number(exitPrice) : undefined,
  };
}

interface RecordedTrade {
  local?: Position | null;
  picker?: unknown;
  pickerError?: string | null;
}

interface SpendForecast {
  daysUsed: number;
  spend90d: number;
  runRate30d: number;
  runRate90d: number;
  byCategory: CategorySpend[];
  recurring: Recurring[];
  method: string;
}

interface HouseholdView {
  recent: Transaction[];
  forecast: SpendForecast;
}

interface FinanceBoard {
  polybot: PolybotStatus;
  polybotEnabled?: boolean;
  holdings: HoldingsView;
  watchlist: WatchlistRow[];
  notes: FinanceNote[];
  positions: Position[];
  picker: PickerStatus;
  pickerEnabled?: boolean;
  pickerUniverse?: string[];
  pickerUniverseCount?: number | null;
  fundamentalsConfigured?: boolean;
  picks: ValidatedPick[];
  sellSignals: SellSignal[];
  rsiThreshold: number;
  dailyPick?: DailyPick | null;
  household: HouseholdView;
}

interface DailyPick {
  day: string;
  asOf: string;
  ticker?: string | null;
  companyName?: string | null;
  why: string;
  model?: string | null;
  candidateCount: number;
}

const POLL_MS = 60_000;
/** How often a running Picker scan is asked whether it is done. */
const SCAN_POLL_MS = 5_000;
/** Ticks the scan may go without ever reporting `scanInProgress` before the
 *  job stops waiting and reports whatever the board now says. */
const SCAN_GRACE_TICKS = 4;

const CATEGORIES = [
  'housing',
  'groceries',
  'transport',
  'utilities',
  'dining',
  'health',
  'subscriptions',
  'income',
  'transfer',
  'uncategorized',
] as const;

/**
 * The reader's currency, carried to the nineteen figures on this tab.
 *
 * A context rather than a prop because every one of those figures is inside a
 * section that already takes five props, and because the failure mode a prop
 * would allow — one section quietly left on the old formatter, rendering `$`
 * beside its neighbours' `CA$` — is exactly the half-converted board the
 * formatter's own rules forbid. The default is the plain USD formatter, so a
 * section rendered outside the provider is still correct rather than empty.
 */
const MoneyContext = createContext<Money>(USD_MONEY);
const useMoney = () => useContext(MoneyContext);

function fmtWhen(iso: string | null | undefined): string {
  if (!iso) return '—';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleString(undefined, { month: 'short', day: 'numeric', year: 'numeric' });
}

function toneFor(n: number | null | undefined, colors: ThemeColors): string {
  if (n == null || Number.isNaN(n) || n === 0) return colors.text;
  return n < 0 ? colors.danger : colors.success;
}

export function FinanceView() {
  // Everything below the GlassView is printed on glass: use the on-glass inks.
  useTheme();
  const colors = getOnGlassColors();
  const [board, setBoard] = useState<FinanceBoard | null>(null);
  const workspaceVisible = useWorkspaceVisible();
  const workspaceVisibleRef = useRef(workspaceVisible);
  workspaceVisibleRef.current = workspaceVisible;
  const readGeneration = useRef(0);
  const optInReadGeneration = useRef(0);
  const optInEditGeneration = useRef(0);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [draft, setDraft] = useState<TradeDraft>(emptyDraft);
  const [area, setArea] = useState<'household' | 'holdings' | 'research'>('household');
  const requestedArea = useAppNavigationRequests(s => s.financeArea);
  useEffect(() => {
    if (!requestedArea) return;
    setArea(requestedArea.area);
    consumeNavigationRequest('financeArea', requestedArea);
  }, [requestedArea]);
  const [optIn, setOptIn] = useState({ polybot: false, picker: false });
  const [currency, setCurrency] = useDisplayCurrency();
  const fx = useFxRates(currency, workspaceVisible);
  const money = makeMoney(currency, fx.rates);

  const readBoard = useCallback(async (): Promise<FinanceBoard | null> => {
    if (!workspaceVisibleRef.current) return null;
    const generation = ++readGeneration.current;
    try {
      const next = await apiFetch<FinanceBoard>('/api/finance');
      if (!workspaceVisibleRef.current || generation !== readGeneration.current) return null;
      setBoard(next);
      setError(null);
      return next;
    } catch (e) {
      if (!workspaceVisibleRef.current || generation !== readGeneration.current) return null;
      setError(e instanceof Error ? e.message : 'Could not load the Finance tab');
      throw e;
    }
  }, []);

  const load = useCallback(async () => {
    try { return await readBoard(); } catch { return null; }
  }, [readBoard]);

  useEffect(() => {
    if (!workspaceVisible) {
      optInReadGeneration.current++;
      return;
    }
    const readId = ++optInReadGeneration.current;
    const editId = optInEditGeneration.current;
    void Promise.all([
      api.readConfig(POLYBOT_ENABLED_KEY).then((v) => v === true).catch(() => false),
      api.readConfig(PICKER_ENABLED_KEY).then((v) => v === true).catch(() => false),
    ]).then(([polybot, picker]) => {
      if (workspaceVisibleRef.current && readId === optInReadGeneration.current && editId === optInEditGeneration.current) {
        setOptIn({ polybot, picker });
      }
    });
    return () => { optInReadGeneration.current++; };
  }, [workspaceVisible]);

  /**
   * The Picker scan, as a job rather than a boolean.
   *
   * The POST returns the moment the daemon accepts the scan, so the old
   * `mutate()` spinner measured the request and not the work: the button
   * ticked "done" while the scanner was still ranking. The scan's real
   * progress lives in `/api/finance`'s `picker.scanInProgress`, so this is the
   * poll-until-terminal shape — and every tick's board is pushed back into the
   * view, which is what keeps the rest of the tab live during a scan.
   *
   * There is no total to report (the scanner never says how many tickers are
   * left), so `JobProgress` draws the honest indeterminate band rather than a
   * fabricated percentage.
   */
  const scanJob = useLongRunningJob<PickerStatus>({
    run: pollingRunner<PickerStatus>({
      begin: async () => {
        await apiFetch('/api/finance/picker/scan', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
        });
      },
      poll: (() => {
        // The scanner may not have flipped `scanInProgress` by the first poll,
        // and a fast scan may already be finished. Neither is a failure — but
        // "never saw it run" must not be reported as a completed scan either,
        // so give it a bounded grace window and then report what the board says.
        let sawRunning = false;
        let quiet = 0;
        return async () => {
          const next = await readBoard();
          // A hidden or superseded read must not publish an obsolete board or
          // conclude a still-running job from stale state.
          if (!next) return { done: false, reading: { stage: 'scanning', status: 'Scan is still running' } };
          const p = next.picker;
          if (!p.reachable) {
            return { done: true, error: p.detail ?? 'the scanner stopped answering' };
          }
          if (p.scanInProgress) {
            sawRunning = true;
            return { done: false, reading: { stage: 'scanning', status: p.detail ?? 'Ranking the universe' } };
          }
          if (!sawRunning && quiet++ < SCAN_GRACE_TICKS) {
            return { done: false, reading: { stage: 'starting', status: 'Waiting for the scanner to pick it up' } };
          }
          return { done: true, result: p };
        };
      })(),
      intervalMs: SCAN_POLL_MS,
    }),
    summarize: (p) =>
      p.results != null
        ? `Scan complete — ${p.results} ranked`
        : 'Scan finished — the scanner reported no ranking',
  });

  // A scan this UI did not start (launchd, another client) still deserves a
  // faster board; one it did start is already being polled by the job above.
  const scanRunning = Boolean(board?.picker.scanInProgress) && !scanJob.running;
  // `financeRev` is bumped by `livenessSync` on the daemon's `finance_changed`
  // frame, which `finance_ledger` emits on every real write — including the
  // agent's, which is the case the poll served worst. A trade the agent records
  // mid-conversation used to sit invisible here for up to a minute while the
  // user watched the tab it happened on. The poll stays as the backstop for
  // everything the ledger does not own (quotes, and the external Picker
  // scanner's progress, neither of which emits).
  const financeRev = useCommandCenter(s => s.financeRev);
  useEffect(() => {
    if (!workspaceVisible) {
      // Invalidate any request started before this workspace was hidden.
      readGeneration.current++;
      return;
    }
    void load();
    return () => { readGeneration.current++; };
  }, [load, scanRunning, financeRev, workspaceVisible]);
  usePollWhenVisible(load, scanRunning ? 10_000 : POLL_MS, workspaceVisible, false);

  // Returns whether the action actually succeeded. The error is still shown in
  // the banner, but the boolean is what lets a Button decide between a success
  // tick and no tick — before this, a failed action looked exactly like a
  // successful one because `mutate` swallowed the throw.
  const mutate = useCallback(async (fn: () => Promise<unknown>): Promise<boolean> => {
    setBusy(true);
    try {
      await fn();
      await load();
      return true;
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Update failed');
      return false;
    } finally {
      setBusy(false);
    }
  }, [load]);

  const view: FinanceBoard | null = board && {
    ...board,
    polybotEnabled: board.polybotEnabled ?? optIn.polybot,
    pickerEnabled: board.pickerEnabled ?? optIn.picker,
    pickerUniverse: board.pickerUniverse ?? [],
    pickerUniverseCount: board.pickerUniverseCount ?? null,
    fundamentalsConfigured: board.fundamentalsConfigured ?? false,
  };

  const setLab = (key: typeof POLYBOT_ENABLED_KEY | typeof PICKER_ENABLED_KEY, on: boolean) => {
    // A config read begun before this user action must not be allowed to win
    // after the write completes (or while it is in flight).
    optInEditGeneration.current++;
    return mutate(async () => {
      await api.upsertConfig(key, on);
      setOptIn((s) => (
        key === POLYBOT_ENABLED_KEY ? { ...s, polybot: on } : { ...s, picker: on }
      ));
    });
  };

  return (
    <MoneyContext.Provider value={money}>
    {/* Finance was the one workspace that painted no background of its own, so
        it showed whatever the shell happened to be and read as a different
        colour from every other tab. `gradient.workspace` is what Projects,
        Grow and Brain all use.

        Written as a JSX comment, because the `//` form here is not a comment
        at all — in child position it is a text node, and it rendered as four
        lines of source across the top of the Finance tab in the shipped app.
        tsc is happy with it; only looking at the screen catches it. */}
    <GlassView style={{ display: 'flex', flexDirection: 'column', height: '100%', fontFamily: font.body, color: colors.text }}>
      <ViewHeader
        title="Finance"
        tabs={view ? (
          <nav aria-label="Finance views" style={{ display: 'flex', flexWrap: 'wrap', gap: space.md }}>
              {(['household', 'holdings', 'research'] as const).map(value => <Button key={value} colors={colors} size="regular"
                variant={area === value ? 'ghostOn' : 'ghost'} aria-pressed={area === value}
                aria-controls={`finance-view-${value}`} onClick={() => setArea(value)}>
                {{ household: 'Household', holdings: 'Holdings', research: 'Research' }[value]}
              </Button>)}
            </nav>
        ) : undefined}
        subtitle="Holdings, household, and research. Optional desks stay off until you turn them on."
        actions={
          <>
            <CurrencyControl
              colors={colors}
              money={money}
              fx={fx}
              onChange={setCurrency}
            />
            <Button colors={colors} size="regular" type="button" onClick={() => load()}>
              Refresh
            </Button>
          </>
        }
      />
      <div className="pa-fin-scroll" style={{ flex: 1, overflow: 'auto', padding: `${space.xxxl}px ${pageInset.x}px 48px` }}>
        {error && (
          <div style={{
            ...type.small,
            color: colors.danger,
            background: warnFill(colors.danger),
            border: `1px solid ${warnFill(colors.danger, 0.35)}`,
            borderRadius: radius.md,
            padding: `${space.lg}px 14px`,
            marginBottom: space.xxl,
          }}
          >
            {error}
          </div>
        )}
        {!board && !error && (
          <div style={{ ...type.small, color: colors.textMuted }}>Loading…</div>
        )}
        {view && (
          <div className="pa-fin-layout" style={{ display: 'flex', flexDirection: 'column', gap: space.xxl }}>
            <section id="finance-view-household" hidden={area !== 'household'}>
              <div data-testid="finance-col-household">
                <HouseholdSection household={view.household} colors={colors} busy={busy} mutate={mutate} setError={setError} />
              </div>
            </section>
            <section id="finance-view-holdings" hidden={area !== 'holdings'}>
              <div data-testid="finance-col-holdings" style={{ display: 'grid', gap: space.xxl }}>
                <HoldingsSummary board={view} colors={colors} />
                <HoldingsSection holdings={view.holdings} rsiThreshold={view.rsiThreshold} picker={view.picker}
                  colors={colors} busy={busy} mutate={mutate} draft={draft} setDraft={setDraft}
                  onRecorded={hint => { if (hint) setError(hint); }} />
              </div>
            </section>
            <section id="finance-view-research" hidden={area !== 'research'}>
              <div style={{ display: 'grid', gap: space.xxl }}>
                <WatchlistSection board={view} colors={colors} busy={busy} mutate={mutate} />
                {view.pickerEnabled && <PicksSection board={view} colors={colors} onPrefill={next => {
                  setDraft(next); setArea('holdings');
                  requestAnimationFrame(() => document.getElementById('finance-holdings-form')?.scrollIntoView({ block: 'center' }));
                }} />}
                <NotesSection board={view} colors={colors} busy={busy} mutate={mutate} />
                <details>
                  <summary style={{ cursor: 'pointer', padding: space.md }}>Research connections and optional desks</summary>
                  <SummaryStrip board={view} colors={colors} busy={busy} scanJob={scanJob} mutate={mutate} setLab={setLab} />
                </details>
              </div>
            </section>
          </div>
        )}
      </div>
    </GlassView>
    </MoneyContext.Provider>
  );
}

/**
 * The display-currency control, and the one place the conversion explains
 * itself.
 *
 * It lives in the view header because it is a Finance display preference and
 * this is Finance's own chrome — one concept, one home. The caption under it
 * is the honesty half and is not optional: a board full of `CA$` figures with
 * no rate and no date on screen is a board asking to be trusted about a number
 * it never showed you. So the rate, its age, and — when there is no rate — the
 * plain sentence saying the board fell back to US dollars all surface here,
 * once, rather than beside every figure.
 */
function CurrencyControl({
  colors, money, fx, onChange,
}: {
  colors: ThemeColors;
  money: Money;
  fx: { asOf: string | number | null; status: FxStatus };
  onChange: (code: string) => void;
}) {
  const line = rateLine(money.display, money.rates);
  return (
    <div style={{ display: 'flex', flexDirection: 'column', alignItems: 'flex-end', gap: space.xxs }}>
      <label style={{ display: 'flex', alignItems: 'center', gap: space.sm, ...type.label, color: colors.textMuted }}>
        Show in
        <Tooltip content={GLOSSARY.displayCurrency}>
          {/* C6: the Field primitive's Select (24px, rim, hover rim, the
              ring; the token chevron). The tooltip attaches to the select
              element itself (Select forwards its ref and handlers). */}
          <Select
            data-testid="finance-currency"
            aria-label="Display currency"
            value={money.requested}
            onChange={(e) => onChange(e.target.value)}
          >
            {DISPLAY_CURRENCIES.map((c) => (
              <option key={c.code} value={c.code}>{c.code}</option>
            ))}
          </Select>
        </Tooltip>
      </label>
      {money.requested !== BASE_CURRENCY && (
        <div
          data-testid="finance-currency-note"
          data-status={fx.status}
          style={{ ...type.micro, color: fx.status === 'ready' ? colors.textMuted : colors.stale }}
        >
          {fx.status === 'ready' && line ? (
            <>
              {line}
              {' · '}
              <AsOf
                asOf={fx.asOf}
                prefix="as of"
                staleAfterMs={FX_STALE_AFTER_MS}
                dot
                data-testid="finance-currency-asof"
              />
            </>
          ) : fx.status === 'loading' ? (
            'Checking the rate…'
          ) : (
            `Rate unavailable — showing ${currencyLabel(BASE_CURRENCY)}`
          )}
        </div>
      )}
    </div>
  );
}

function SummaryStrip({
  board, colors, busy, scanJob, mutate, setLab,
}: {
  board: FinanceBoard;
  colors: ThemeColors;
  busy: boolean;
  /** Threaded down from the view, whose board refresh IS this job's poll. */
  scanJob: LongRunningJob<PickerStatus>;
  mutate: (fn: () => Promise<unknown>) => Promise<boolean>;
  setLab: (key: typeof POLYBOT_ENABLED_KEY | typeof PICKER_ENABLED_KEY, on: boolean) => Promise<boolean>;
}) {
  const money = useMoney();
  const p = board.polybot;
  const asOf = p.asOf || p.lastUpdated;
  // Lives here, not in PickerControls, so the "your list: empty" line in the
  // card caption can open the very form it tells the user to use.
  const [showPickerAdd, setShowPickerAdd] = useState(false);
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: space.xl }}>
      <div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fit, minmax(220px, 1fr))', gap: space.xl, alignItems: 'start' }}>
        {board.polybotEnabled && (
          <Card colors={colors} warn={p.stale} testId="finance-polybot-card">
            <Eyebrow colors={colors}>Polybot</Eyebrow>
            <Hero
              colors={colors}
              value={money.fmt(p.currentBalance)}
              tone={p.stale ? colors.warning : colors.text}
            />
            {/* The mechanism around this sentence already escalates correctly —
                warning border on the card, warning tone on the hero figure —
                but the sentence that actually SAYS the balance is 110 days old
                rendered at the same muted caption weight as the routine "Live
                file" line it replaces. The one line carrying the bad news was
                the quietest thing in the card. It now takes small weight and
                the warning tone whenever it is the stale variant, so the words
                and the chrome say the same thing. */}
            <div
              data-testid="finance-polybot-freshness"
              data-stale={p.stale ? 'true' : 'false'}
              style={p.stale
                ? { ...type.small, color: colors.warning, fontWeight: 600, marginTop: space.xs }
                : { ...type.caption, color: colors.textMuted, marginTop: space.xs }}
            >
              {p.stale
                ? `As of ${fmtWhen(asOf)}${p.staleDays != null ? ` · ${p.staleDays}d stale` : ''}`
                : p.paused
                  ? 'Paused · live file'
                  : `Live file · ${fmtWhen(asOf)}`}
            </div>
            <div style={{ display: 'flex', gap: 14, marginTop: space.lg, flexWrap: 'wrap' }}>
              <Mini colors={colors} label="Realized" value={money.signed(p.realizedPnl)} tone={toneFor(p.realizedPnl, colors)} />
              <Mini colors={colors} label="Open" value={money.fmt(p.openExposure)} />
              <Mini colors={colors} label="Trades" value={p.tradeCount != null ? String(p.tradeCount) : '—'} />
            </div>
            <div style={{ ...type.caption, color: colors.textMuted, marginTop: space.md }}>
              {p.running ? `Running${p.pid != null ? ` · pid ${p.pid}` : ''}` : 'Process down'}
              {p.paused ? ' · paused' : ''}
              {p.credentialsReady ? ' · keys in keychain' : ' · keys missing'}
            </div>
            <div style={{ marginTop: space.lg }}>
              <PolybotControls polybot={p} colors={colors} busy={busy} mutate={mutate} setLab={setLab} />
            </div>
          </Card>
        )}



        {board.pickerEnabled && (
          <Card colors={colors} warn={!board.picker.reachable && (board.pickerUniverse?.length ?? 0) === 0} testId="finance-picker-card">
            <Eyebrow colors={colors}>Picker</Eyebrow>
            <Hero
              colors={colors}
              value={board.picker.reachable ? (board.picker.scanInProgress ? 'Scanning' : 'Up') : ((board.pickerUniverse?.length ?? 0) ? 'Your list' : 'Idle')}
              tone={board.picker.reachable ? colors.success : colors.text}
            />
            {/* Two different lists used to share the word "universe": the
                scanner's own exchange-listing cache (tens of thousands of
                names it *could* rank) and the handful the user typed in. The
                card showed only the first, labelled as if it were the second.
                They now get separate lines and separate words. */}
            <div data-testid="picker-scanner-pool" style={{ ...type.caption, color: colors.textMuted, marginTop: space.xs }}>
              {(board.pickerUniverseCount ?? 0) > 0
                ? `Scanner pool · ${board.pickerUniverseCount?.toLocaleString()} tickers it can rank`
                : board.picker.reachable
                  ? `${board.picker.results != null ? `${board.picker.results} ranked` : 'ready'}${board.picker.scanDate ? ` · ${board.picker.scanDate}` : ''}`
                  : 'Connected when the scanner is up'}
            </div>
            <div
              data-testid="picker-your-tickers"
              style={{ ...type.caption, color: colors.textMuted, marginTop: space.xxs, display: 'flex', gap: space.sm, alignItems: 'baseline', flexWrap: 'wrap' }}
            >
              {(board.pickerUniverse?.length ?? 0) > 0
                ? `Your tickers · ${board.pickerUniverse?.length} you added`
                : 'Your tickers · none yet, so picks come from the whole pool'}
              {(board.pickerUniverse?.length ?? 0) === 0 && (
                <Button size="legacy"
                  colors={colors}
                  variant="bare"
                  type="button"
                  data-testid="picker-add-hint"
                  style={{ color: colors.accentText, textDecoration: 'underline', padding: 0 }}
                  onClick={() => setShowPickerAdd(() => true)}
                >
                  Add ticker
                </Button>
              )}
            </div>
            <div style={{ marginTop: space.lg }}>
              <PickerControls
                picker={board.picker}
                universe={board.pickerUniverse ?? []}
                colors={colors}
                busy={busy}
                scanJob={scanJob}
                mutate={mutate}
                setLab={setLab}
                showAdd={showPickerAdd}
                setShowAdd={(fn) => setShowPickerAdd(fn)}
              />
            </div>
          </Card>
        )}
      </div>
      {(!board.polybotEnabled || !board.pickerEnabled) && (
        <LabsRow
          polybotOn={Boolean(board.polybotEnabled)}
          pickerOn={Boolean(board.pickerEnabled)}
          colors={colors}
          busy={busy}
          setLab={setLab}
        />
      )}
      <FundamentalsKey compact onChanged={() => void mutate(async () => undefined)} />
    </div>
  );
}

function HoldingsSummary({ board, colors }: { board: FinanceBoard; colors: ThemeColors }) {
  const money = useMoney();
  const h = board.holdings;
  const trend = h.trend ?? [];
  const empty = h.rows.length === 0;
  const change = trend.length >= 2 ? trend[trend.length - 1] - trend[trend.length - 2] : null;
  const caption = (
    <>
      Net P&amp;L · {h.openCount} open
      {' · '}
      {h.source === 'picker' ? 'Picker journal' : 'local ledger'}
    </>
  );
  return (
    <div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fit, minmax(240px, 1fr))', gap: space.xl }}>
      <HeroStat
        colors={colors}
        testId="finance-holdings-card"
        label="Holdings"
        value={empty ? '—' : money.signed(h.netPnl)}
        tone={empty ? undefined : toneFor(h.netPnl, colors)}
        caption={empty
          ? 'No trades recorded. This ledger does not represent a connected portfolio. Record one under Lots below and the P&L and its trend land here.'
          : caption}
        delta={change == null ? null : {
          text: money.signed(change), up: change >= 0, tone: change === 0 ? 'flat' : change > 0 ? 'good' : 'bad', label: 'latest move',
        }}
        series={trend}
        seriesLabel="Holdings net P&L trend"
        seriesTestId="holdings-sparkline"
        style={{ gridColumn: 'span 2', minWidth: 'min(100%, 320px)' }}
      />
      <HeroStat colors={colors} label="Unrealized" value={money.signed(h.netUnrealized)} tone={toneFor(h.netUnrealized, colors)} caption="Open lots, at the last quote" />
      <HeroStat colors={colors} label="Realized" value={money.signed(h.netRealized)} tone={toneFor(h.netRealized, colors)} caption="Closed lots" />
    </div>
  );
}

function LabsRow({
  polybotOn, pickerOn, colors, busy, setLab,
}: {
  polybotOn: boolean;
  pickerOn: boolean;
  colors: ThemeColors;
  busy: boolean;
  setLab: (key: typeof POLYBOT_ENABLED_KEY | typeof PICKER_ENABLED_KEY, on: boolean) => Promise<boolean>;
}) {
  const [dialog, setDialog] = useState<'polybot' | 'picker' | null>(null);
  return (
    <>
      <div
        data-testid="finance-labs-row"
        style={{
          display: 'flex',
          gap: space.md,
          flexWrap: 'wrap',
          alignItems: 'center',
        }}
      >
        {!polybotOn && (
          <Button
            colors={colors}
            size="regular"
            type="button"
            data-testid="finance-enable-polybot"
            disabled={busy}
            onClick={() => setDialog('polybot')}
          >
            Turn on Polybot
          </Button>
        )}
        {!pickerOn && (
          <Button
            colors={colors}
            size="regular"
            type="button"
            data-testid="finance-enable-picker"
            disabled={busy}
            onClick={() => setDialog('picker')}
          >
            Turn on Picker
          </Button>
        )}
        <span style={{ ...type.caption, color: colors.textMuted }}>
          Optional desks. Off until you opt in.
        </span>
      </div>
      {dialog === 'polybot' && (
        <DisclaimerDialog
              title="Turn on Polybot"
              body={POLYBOT_DISCLAIMER}
              confirmLabel="I understand this can lose real money"
              colors={colors}
              busy={busy}
              onCancel={() => setDialog(null)}
              onConfirm={() => {
                void setLab(POLYBOT_ENABLED_KEY, true).then(() => setDialog(null));
              }}
        />
      )}
      {dialog === 'picker' && (
        <DisclaimerDialog
              title="Turn on Picker"
              body={PICKER_DISCLAIMER}
              confirmLabel="Enable Picker"
              colors={colors}
              busy={busy}
              requireCheck={false}
              onCancel={() => setDialog(null)}
              onConfirm={() => {
                void setLab(PICKER_ENABLED_KEY, true).then(() => setDialog(null));
              }}
        />
      )}
    </>
  );
}

function DisclaimerDialog({
  title, body, confirmLabel, colors, busy, onCancel, onConfirm, requireCheck = true,
}: {
  title: string;
  body: string;
  confirmLabel: string;
  colors: ThemeColors;
  busy: boolean;
  onCancel: () => void;
  onConfirm: () => void;
  requireCheck?: boolean;
}) {
  const [checked, setChecked] = useState(!requireCheck);
  return (
    <div
      data-testid="finance-disclaimer"
      style={{
        border: `1px solid ${colors.border}`,
        borderRadius: radius.lg,
        padding: `${space.xl}px 14px`,
        background: colors.bgDeeper,
        maxWidth: 560,
      }}
    >
      <div style={{ ...type.label, color: colors.textMuted, marginBottom: space.md }}>{title}</div>
      <p style={{ ...type.small, color: colors.text, margin: 0, lineHeight: 1.5 }}>{body}</p>
      {requireCheck && (
        <label style={{ display: 'flex', gap: space.md, alignItems: 'flex-start', marginTop: space.xl, ...type.caption, color: colors.text }}>
          <input
            type="checkbox"
            data-testid="finance-disclaimer-check"
            checked={checked}
            onChange={(e) => setChecked(e.target.checked)}
            style={{ marginTop: space.xxs }}
          />
          <span>I have read this. The bot can place real orders.</span>
        </label>
      )}
      <div style={{ display: 'flex', gap: space.md, marginTop: space.xl }}>
        <Button
          colors={colors}
          size="regular"
          variant="primary"
          type="button"
          pending={busy}
          disabled={busy || !checked}
          onClick={onConfirm}
        >
          {confirmLabel}
        </Button>
        <Button colors={colors} size="regular" type="button" disabled={busy} onClick={onCancel}>
          Cancel
        </Button>
      </div>
    </div>
  );
}

function PolybotControls({
  polybot, colors, busy, mutate, setLab,
}: {
  polybot: PolybotStatus;
  colors: ThemeColors;
  busy: boolean;
  mutate: (fn: () => Promise<unknown>) => Promise<boolean>;
  setLab: (key: typeof POLYBOT_ENABLED_KEY | typeof PICKER_ENABLED_KEY, on: boolean) => Promise<boolean>;
}) {
  const [showKeys, setShowKeys] = useState(false);
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: space.md }}>
      <div style={{ display: 'flex', gap: space.sm, flexWrap: 'wrap', alignItems: 'center' }}>
        <Button
          colors={colors}
          size="regular"
          variant={polybot.running && !polybot.paused ? 'ghost' : 'primary'}
          type="button"
          data-testid="polybot-start"
          disabled={busy || (Boolean(polybot.running) && !polybot.paused)}
          onClick={() => mutate(() =>
            apiFetch('/api/finance/polybot/start', { method: 'POST', headers: { 'Content-Type': 'application/json' } }),
          )}
        >
          {polybot.running && !polybot.paused ? 'Running' : polybot.paused ? 'Resume' : 'Start'}
        </Button>
        <Button
          colors={colors}
          size="regular"
          type="button"
          data-testid="polybot-pause"
          disabled={busy || !polybot.running || polybot.paused}
          onClick={() => mutate(() =>
            apiFetch('/api/finance/polybot/pause', { method: 'POST', headers: { 'Content-Type': 'application/json' } }),
          )}
        >
          Pause
        </Button>
        <Button
          colors={colors}
          size="regular"
          type="button"
          data-testid="polybot-scan"
          disabled={busy || polybot.paused || polybot.scanRequested}
          onClick={() => mutate(() =>
            apiFetch('/api/finance/polybot/scan', { method: 'POST', headers: { 'Content-Type': 'application/json' } }),
          )}
        >
          {polybot.scanRequested ? 'Scan queued…' : 'Scan now'}
        </Button>
        <Button
          colors={colors}
          size="regular"
          type="button"
          aria-expanded={showKeys}
          onClick={() => setShowKeys((v) => !v)}
        >
          {showKeys ? 'Hide keys' : 'Keys'}
        </Button>
        <Button
          colors={colors}
          size="regular"
          type="button"
          disabled={busy}
          onClick={() => setLab(POLYBOT_ENABLED_KEY, false)}
        >
          Turn off
        </Button>
      </div>
      <Expand open={showKeys}>
<PolybotKeys compact onChanged={() => void mutate(async () => undefined)} />
</Expand>
    </div>
  );
}

function PickerControls({
  picker, universe, colors, busy, scanJob, mutate, setLab, showAdd, setShowAdd,
}: {
  picker: PickerStatus;
  universe: string[];
  colors: ThemeColors;
  busy: boolean;
  /** Owned by the view, because its poll is the view's board refresh. */
  scanJob: LongRunningJob<PickerStatus>;
  mutate: (fn: () => Promise<unknown>) => Promise<boolean>;
  setLab: (key: typeof POLYBOT_ENABLED_KEY | typeof PICKER_ENABLED_KEY, on: boolean) => Promise<boolean>;
  /** Owned by the card so the "Your tickers · none yet" caption can open the
   *  same form its own link points at. */
  showAdd: boolean;
  setShowAdd: (fn: (v: boolean) => boolean) => void;
}) {
  const [draft, setDraft] = useState('');
  const [added, setAdded] = useState(false);

  const saveExtras = (next: string[]) =>
    mutate(() => api.upsertConfig(PICKER_UNIVERSE_KEY, next.join('\n')));

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: space.md }}>
      <div style={{ display: 'flex', gap: space.sm, flexWrap: 'wrap', alignItems: 'center' }}>
        <Button
          colors={colors}
          size="regular"
          type="button"
          data-testid="picker-start"
          disabled={busy || picker.reachable}
          onClick={() => mutate(() =>
            apiFetch('/api/finance/picker/start', { method: 'POST', headers: { 'Content-Type': 'application/json' } }),
          )}
        >
          {picker.reachable ? 'Scanner up' : 'Start scanner'}
        </Button>
        <Button
          colors={colors}
          size="regular"
          type="button"
          data-testid="picker-scan"
          disabled={busy || picker.scanInProgress || scanJob.running}
          // The job owns the in-flight state from here on, so the button must
          // not also hold a spinner for the accept-POST: two indicators for one
          // scan is how "is it still going?" became unanswerable.
          minPendingMs={0}
          onClick={() => { void scanJob.start(); }}
        >
          {picker.scanInProgress || scanJob.running ? 'Scan running…' : 'Run scan'}
        </Button>
        <Button
          colors={colors}
          size="regular"
          variant={showAdd ? 'ghostOn' : 'ghost'}
          type="button"
          id="picker-add-ticker"
          data-testid="picker-add-ticker"
          aria-expanded={showAdd}
          onClick={() => setShowAdd((v) => !v)}
        >
          {showAdd ? 'Hide add' : 'Add ticker'}
        </Button>
        <Button
          colors={colors}
          size="regular"
          type="button"
          disabled={busy}
          onClick={() => setLab(PICKER_ENABLED_KEY, false)}
        >
          Turn off
        </Button>
      </div>
      <JobProgress job={scanJob} label="Picker scan" />
      {universe.length > 0 && (
        <div style={{ display: 'flex', gap: space.sm, flexWrap: 'wrap' }} data-testid="picker-extras">
          {universe.map((t) => (
            <span
              key={t}
              style={{
                ...type.micro,
                display: 'inline-flex',
                alignItems: 'center',
                gap: space.xs,
                border: `1px solid ${colors.border}`,
                borderRadius: radius.sm,
                padding: `${space.xxs}px ${space.sm}px`,
                fontFamily: font.mono,
              }}
            >
              {t}
              <Button size="legacy"
                colors={colors}
                variant="bare"
                type="button"
                disabled={busy}
                aria-label={`Remove ${t}`}
                flashSuccess={false}
                onClick={() => saveExtras(universe.filter((x) => x !== t))}
                // The one clean corner-offset relationship on this screen
                // (D4): the × sits inside a radius.sm tag with 2px of
                // vertical padding, so its own hover backer is concentric to
                // the tag's corner rather than reusing the tag's radius
                // outright.
                style={{ '--pa-btn-radius': `${concentric(radius.sm, 2)}px` } as CSSProperties}
              >
                ×
              </Button>
            </span>
          ))}
        </div>
      )}
      <Expand open={showAdd}>
<form
          data-testid="picker-universe"
          onSubmit={(e) => {
            e.preventDefault();
            const next = appendUniverse(universe, draft);
            void saveExtras(next).then((ok) => {
              if (!ok) return;
              setDraft('');
              setAdded(true);
              setTimeout(() => setAdded(false), SUCCESS_FLASH_MS);
            });
          }}
          style={{ display: 'flex', gap: space.sm, flexWrap: 'wrap', alignItems: 'center' }}
        >
          <TextField
            value={draft}
            onChange={(e) => setDraft(e.target.value)}
            placeholder="AAPL, SHOP.TO — names you want ranked"
            aria-label="Names to rank"
            style={{ flex: 1, minWidth: 140 }}
          />
          <Button
            colors={colors}
            size="regular"
            variant="primary"
            type="submit"
            data-testid="picker-universe-add"
            pending={busy}
            success={added}
            disabled={busy || parseUniverse(draft).length === 0}
          >
            Add
          </Button>
        </form>
</Expand>
    </div>
  );
}

/** The trade-entry/edit form's card look — shared by the top-of-section "new
 *  trade" form and each row's inline "edit this trade" expansion, so the two
 *  read as the same control rather than a form that looks different depending
 *  on where it opened. */
function tradeFormCardStyle(colors: ThemeColors): CSSProperties {
  return {
    border: `1px solid ${colors.border}`,
    borderRadius: radius.sm,
    padding: space.xl,
    display: 'flex',
    flexDirection: 'column',
    gap: space.lg,
    background: colors.bgDeeper,
  };
}

/** The ticker/company/dates/prices/notes fields, shared between the top
 *  "record a new trade" form and a row's inline "edit this trade" form —
 *  one field set, so the two can never drift apart. */
function TradeFormFields({
  draft, setDraft, money, colors,
}: {
  draft: TradeDraft;
  setDraft: (d: TradeDraft) => void;
  money: ReturnType<typeof useMoney>;
  colors: ThemeColors;
}) {
  return (
    <>
      <div style={{ display: 'flex', gap: space.lg, flexWrap: 'wrap' }}>
        <Field colors={colors} label="Ticker">
          <TextField value={draft.ticker} onChange={(e) => setDraft({ ...draft, ticker: e.target.value })} placeholder="SHOP.TO" style={FIELD_MIN} required />
        </Field>
        <Field colors={colors} label="Company">
          <TextField value={draft.company} onChange={(e) => setDraft({ ...draft, company: e.target.value })} placeholder="defaults to ticker" style={FIELD_MIN} />
        </Field>
        <Field colors={colors} label="Entry date">
          <TextField value={draft.date} onChange={(e) => setDraft({ ...draft, date: e.target.value })} placeholder="YYYY-MM-DD" style={FIELD_MIN} required />
        </Field>
        <Field colors={colors} label={money.converting ? `Entry price (${BASE_CURRENCY})` : 'Entry price'}>
          <TextField value={draft.price} onChange={(e) => setDraft({ ...draft, price: e.target.value })} placeholder="0.00" style={FIELD_MIN} required />
        </Field>
        <Field colors={colors} label="Shares">
          <TextField value={draft.shares} onChange={(e) => setDraft({ ...draft, shares: e.target.value })} placeholder="0" style={FIELD_MIN} required />
        </Field>
      </div>
      <div style={{ display: 'flex', gap: space.lg, flexWrap: 'wrap' }}>
        <Field colors={colors} label="Exit date">
          <TextField value={draft.exitDate} onChange={(e) => setDraft({ ...draft, exitDate: e.target.value })} placeholder="YYYY-MM-DD" style={FIELD_MIN} />
        </Field>
        <Field colors={colors} label={money.converting ? `Exit price (${BASE_CURRENCY})` : 'Exit price'}>
          <TextField value={draft.exitPrice} onChange={(e) => setDraft({ ...draft, exitPrice: e.target.value })} placeholder="0.00" style={FIELD_MIN} />
        </Field>
        <Field colors={colors} label="Notes" wide>
          <TextField value={draft.notes} onChange={(e) => setDraft({ ...draft, notes: e.target.value })} placeholder="Why you took it" style={{ minWidth: 220 }} />
        </Field>
      </div>
    </>
  );
}

function HoldingsSection({
  holdings, rsiThreshold, picker, colors, busy, mutate, draft, setDraft, onRecorded,
}: {
  holdings: HoldingsView;
  rsiThreshold: number;
  picker: PickerStatus;
  colors: ThemeColors;
  busy: boolean;
  mutate: (fn: () => Promise<unknown>) => Promise<boolean>;
  draft: TradeDraft;
  setDraft: (d: TradeDraft) => void;
  onRecorded: (hint: string | null) => void;
}) {
  const money = useMoney();
  const [filter, setFilter] = useState<'open' | 'all'>('open');
  const [showForm, setShowForm] = useState(false);
  const editing = Boolean(draft.editingId);
  const rows = holdings.rows.filter((r) => filter === 'all' || !r.exitDate);

  const onSubmit = (e: FormEvent) => {
    e.preventDefault();
    void mutate(async () => {
      const payload = tradePayload(draft);
      const pickerSourced = draft.source === 'picker';
      const path = draft.editingId
        ? pickerSourced
          ? `/api/finance/picker/trades/${encodeURIComponent(draft.editingId)}`
          : `/api/finance/positions/${encodeURIComponent(draft.editingId)}`
        : '/api/finance/picker/trades';
      const res = await apiFetch<RecordedTrade>(path, {
        method: draft.editingId ? 'PATCH' : 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload),
      });
      setDraft(emptyDraft());
      setShowForm(false);
      onRecorded(
        res.pickerError
          ? `Saved on this tab. Scanner history was not updated (${res.pickerError}).`
          : null,
      );
    });
  };

  // Benchmark research §9 (dagK 2026-09-25, Finance lots): Edit used to jump
  // the whole card's attention to a form pinned above the table — one lot's
  // detail rendered on a "separate surface" from the row it belonged to, and
  // on a long list that meant scrolling away from what you clicked. Editing
  // now expands THAT row, in place, the same way Close already does just
  // below it (`LotActions`) — so the top form is reserved for a brand-new
  // trade and never doubles as the edit surface.
  const onEdit = (row: HoldingRow) => {
    setDraft(draftFromRow(row));
    // The top form and a row's inline edit are mutually exclusive surfaces
    // (see the comment above `onSubmit`) — closing this out here, not just
    // relying on the `showForm && !editing` render guard to hide it, is what
    // stops a stale `showForm=true` from popping the top form back open,
    // freshly blanked, the moment this edit is later cancelled.
    setShowForm(false);
    // The edit form expands INSIDE its row now, so the row has to stay in the
    // filtered list for it to have anywhere to render — a closed lot edited
    // while "Open" is selected would otherwise vanish along with its form.
    if (filter === 'open' && row.exitDate) setFilter('all');
  };

  return (
    <Card colors={colors} solid>
      <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'baseline', gap: space.xl, marginBottom: space.xl }}>
        <SectionTitle colors={colors}>Lots</SectionTitle>
        <Button
          colors={colors}
          size="regular"
          type="button"
          aria-expanded={showForm || editing}
          onClick={() => {
            // Editing already expands its own row; this button's job here is
            // only to cancel that, never to also pop the new-trade form open
            // (`showForm` is reset too, defensively — `onEdit` already clears
            // it on entry, but a stale `true` here would otherwise reopen the
            // top form the instant `editing` goes back to false).
            if (editing) { setDraft(emptyDraft()); setShowForm(false); return; }
            setShowForm((s) => !s);
          }}
        >
          {showForm || editing ? 'Hide form' : 'Record a trade'}
        </Button>
      </div>
      <p style={{ ...type.caption, color: colors.textMuted, margin: '0 0 12px' }}>
        Journal of trades already made. Does not buy or sell
        {!picker.reachable ? ' — scanner is down, lots stay on this tab.' : '.'}
      </p>
      {showForm && !editing && (
        <form
          id="finance-holdings-form"
          onSubmit={onSubmit}
          style={tradeFormCardStyle(colors)}
        >
          <div style={{ ...type.label, color: colors.textMuted }}>Record a trade already made</div>
          <TradeFormFields draft={draft} setDraft={setDraft} money={money} colors={colors} />
          <div style={{ display: 'flex', gap: space.md }}>
            <Button colors={colors} size="regular" variant="primary" type="submit" pending={busy} disabled={busy}>
              Record trade
            </Button>
          </div>
        </form>
      )}
      {holdings.rows.length === 0 ? (
        <p style={{ ...type.small, color: colors.textMuted, margin: 0 }}>
          No lots yet. Record a trade you already made.
        </p>
      ) : (
        <>
          <div style={{ display: 'flex', gap: space.sm, marginBottom: space.lg }}>
            <Button colors={colors} size="regular" variant={filter === 'open' ? 'ghostOn' : 'ghost'} type="button" aria-pressed={filter === 'open'} onClick={() => setFilter('open')}>
              Open ({holdings.openCount})
            </Button>
            <Button colors={colors} size="regular" variant={filter === 'all' ? 'ghostOn' : 'ghost'} type="button" aria-pressed={filter === 'all'} onClick={() => setFilter('all')}>
              All ({holdings.rows.length})
            </Button>
          </div>
          <div style={{ overflowX: 'auto', minWidth: 0 }}>
          {/* Only this table takes a floor: it is the one inside an
              `overflowX: auto` wrapper, so below the floor the wrapper
              scrolls. The household and watchlist tables have no wrapper —
              a floor there would push them out of their card. */}
          <table style={{ ...tableStyle(), tableLayout: 'fixed', minWidth: LOTS_TABLE_MIN_WIDTH }}>
            {/* Measured at a 530px table (the ~570px Finance column, QA
                2026-09-24): share count and RSI are short, the signed P&L in
                a converted currency ("+CA$1,926.06") is the widest figure, and
                the actions column holds Edit / Close / Remove on one line.
                Symbol and mark split what is left. */}
            <colgroup>
              <col />
              <col style={{ width: LOTS_SHARES_COL }} />
              <col />
              <col style={{ width: LOTS_PNL_COL }} />
              <col style={{ width: LOTS_RSI_COL }} />
              <col style={{ width: LOTS_ACTIONS_COL }} />
            </colgroup>
            <thead>
              <tr>
                <th style={th(colors)}>Symbol</th>
                <th style={{ ...th(colors), textAlign: 'right' }}>Shares</th>
                <th style={{ ...th(colors), textAlign: 'right' }}>Mark</th>
                <th style={{ ...th(colors), textAlign: 'right' }}>P&amp;L</th>
                <th style={{ ...th(colors), textAlign: 'right' }}>RSI</th>
                <th style={th(colors)} />
              </tr>
            </thead>
            <tbody>
              {rows.map((p) => {
                const closed = Boolean(p.exitDate);
                const rsiHot = Boolean(p.sellSignal) || (!closed && p.rsi != null && p.rsi >= rsiThreshold);
                const pnl = closed ? p.realized : p.unrealized;
                // A closed lot's mark is its exit price, so a failed quote only
                // matters (and only gets a fix-it line) while the lot is open.
                const quoteFailed = !closed && Boolean(p.quoteError);
                const symbolHint = quoteFailed && classifyQuoteError(p.quoteError) === 'unknown-symbol'
                  ? unknownSymbolHint(p.symbol)
                  : null;
                const isEditingRow = editing && draft.editingId === p.id;
                // The hint row (or the inline edit form) sits under its lot,
                // so the lot's own cells drop their rule and the pair reads
                // as one row.
                const cell: CSSProperties = symbolHint || isEditingRow ? { ...td(colors), borderBottom: 'none' } : td(colors);
                return (
                  <Fragment key={p.id}>
                  <tr style={closed ? { opacity: 0.55 } : undefined}>
                    <td style={cell}>
                      <div style={{ fontWeight: 600 }}>{p.symbol}</div>
                      <div style={{ ...type.caption, color: colors.textMuted }}>
                        {closed ? `${p.entryDate} → ${p.exitDate}` : p.entryDate}
                      </div>
                    </td>
                    <td style={{ ...cell, textAlign: 'right', ...tabularNums }}>{p.shares}</td>
                    <td style={{ ...cell, textAlign: 'right', ...tabularNums }}>
                      {closed ? (
                        money.fmt(p.exitPrice)
                      ) : quoteFailed ? (
                        <NoPrice reason={p.quoteError ?? ''} colors={colors} />
                      ) : (
                        money.fmt(p.last, { source: p.quote?.currency })
                      )}
                    </td>
                    <td style={{ ...cell, textAlign: 'right', ...tabularNums, color: toneFor(pnl, colors), fontWeight: 600 }}>
                      {money.signed(pnl)}
                      {!closed && p.unrealizedPct != null ? (
                        <div style={{ ...type.caption, color: colors.textMuted, fontWeight: 400 }}>{money.pct(p.unrealizedPct)}</div>
                      ) : null}
                    </td>
                    <td style={{ ...cell, textAlign: 'right', ...tabularNums, color: rsiHot ? colors.danger : colors.text }}>
                      {p.rsi != null ? p.rsi.toFixed(1) : '—'}
                    </td>
                    <td style={{ ...cell, paddingRight: 0 }}>
                      <LotActions
                        row={p}
                        colors={colors}
                        busy={busy}
                        mutate={mutate}
                        onEdit={() => onEdit(p)}
                      />
                    </td>
                  </tr>
                  {symbolHint && (
                    <tr data-testid="lot-symbol-hint">
                      <td colSpan={6} style={{ ...td(colors), ...type.caption, color: colors.textMuted, paddingTop: 0 }}>
                        {symbolHint}
                      </td>
                    </tr>
                  )}
                  {isEditingRow && (
                    // Benchmark research §9: the lot's detail expands IN this
                    // row rather than opening on a separate surface — same
                    // fields, same submit path (`onSubmit` above already
                    // branches on `draft.editingId`), just anchored to the
                    // lot it edits instead of the top of the card.
                    <tr data-testid="lot-edit-row">
                      <td colSpan={6} style={{ ...td(colors), paddingTop: 0 }}>
                        <form onSubmit={onSubmit} style={tradeFormCardStyle(colors)}>
                          <div style={{ ...type.label, color: colors.textMuted }}>Edit trade</div>
                          <TradeFormFields draft={draft} setDraft={setDraft} money={money} colors={colors} />
                          <div style={{ display: 'flex', gap: space.md }}>
                            <Button colors={colors} size="regular" variant="primary" type="submit" pending={busy} disabled={busy}>
                              Save trade
                            </Button>
                            <Button colors={colors} size="regular" type="button" disabled={busy} onClick={() => { setDraft(emptyDraft()); setShowForm(false); }}>
                              Cancel
                            </Button>
                          </div>
                        </form>
                      </td>
                    </tr>
                  )}
                  </Fragment>
                );
              })}
            </tbody>
          </table>
          </div>
        </>
      )}
    </Card>
  );
}

function LotActions({
  row, colors, busy, mutate, onEdit,
}: {
  row: HoldingRow;
  colors: ThemeColors;
  busy: boolean;
  mutate: (fn: () => Promise<unknown>) => Promise<boolean>;
  onEdit: () => void;
}) {
  const money = useMoney();
  const [closing, setClosing] = useState(false);
  const [exitDate, setExitDate] = useState(todayIso());
  const [exitPrice, setExitPrice] = useState(row.last != null ? String(row.last) : '');
  const pickerSourced = row.source === 'picker';
  const closePath = pickerSourced
    ? `/api/finance/picker/trades/${encodeURIComponent(row.id)}/close`
    : `/api/finance/positions/${encodeURIComponent(row.id)}/close`;
  const deletePath = pickerSourced
    ? `/api/finance/picker/trades/${encodeURIComponent(row.id)}`
    : `/api/finance/positions/${encodeURIComponent(row.id)}`;

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: space.sm, alignItems: 'flex-end', minWidth: 0 }}>
      {/* One line at the lots table's working width (QA 2026-09-24: at a
          ~570px column the three full-size buttons wrapped and doubled every
          row). Compact padding, not hidden actions — Remove stays a visible,
          danger-inked button rather than moving into a menu. */}
      <div data-testid="lot-actions" style={{ display: 'flex', gap: space.xs, flexWrap: 'nowrap', justifyContent: 'flex-end', whiteSpace: 'nowrap' }}>
        <Button size="legacy" colors={colors} type="button" disabled={busy} onClick={onEdit} style={LOT_ACTION_PAD}>Edit</Button>
        {!row.exitDate && (
          <Button size="legacy" colors={colors} type="button" disabled={busy} aria-expanded={closing} onClick={() => setClosing((c) => !c)} style={LOT_ACTION_PAD}>
            Close
          </Button>
        )}
        <Button size="legacy"
          colors={colors}
          type="button"
          disabled={busy}
          aria-label={`Remove ${row.symbol} lot`}
          onClick={() => mutate(() => apiFetch(deletePath, { method: 'DELETE' }))}
          style={{
            ...LOT_ACTION_PAD,
            '--pa-btn-fg': colors.danger,
            '--pa-btn-border-hover': colors.danger,
            '--pa-btn-bg-hover': warnFill(colors.danger, 0.1),
          } as CSSProperties}
        >
          Remove
        </Button>
      </div>
      {closing && !row.exitDate && (
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void mutate(() =>
              apiFetch(closePath, {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ exitDate, exitPrice: Number(exitPrice) }),
              }),
            );
          }}
          style={{ display: 'flex', gap: space.sm }}
        >
          <TextField value={exitDate} onChange={(e) => setExitDate(e.target.value)} aria-label="Exit date" style={{ minWidth: 110 }} required />
          {/* The journal is recorded, not converted — the number typed here is
              the one that gets stored, so the field says which currency it is
              in whenever the board around it is showing another. */}
          <TextField
            value={exitPrice}
            onChange={(e) => setExitPrice(e.target.value)}
            aria-label={money.converting ? `Exit price (${BASE_CURRENCY})` : 'Exit price'}
            placeholder={money.converting ? `Exit price (${BASE_CURRENCY})` : 'Exit price'}
            style={{ minWidth: 80 }}
            required
          />
          <Button colors={colors} size="regular" variant="primary" type="submit" pending={busy} disabled={busy}>Mark closed</Button>
        </form>
      )}
    </div>
  );
}

/** A lot action button's compact padding — see `LotActions`. */
const LOT_ACTION_PAD = { '--pa-btn-pad': `${space.xs}px ${space.sm}px` } as CSSProperties;

/**
 * The mark cell when the quote could not be fetched. The backend's reason is a
 * full sentence and the mark column is a number's width, so the cell says
 * "No price" and the reason rides on the shared Tooltip (hover/focus) and in
 * screen-reader text, never inline where it wraps the row to seven lines.
 */
function NoPrice({ reason, colors }: { reason: string; colors: ThemeColors }) {
  return (
    <Tooltip content={reason}>
      <span
        tabIndex={0}
        data-testid="quote-no-price"
        style={{ color: colors.textMuted, cursor: 'help', borderBottom: `1px dotted ${colors.border}`, whiteSpace: 'nowrap' }}
      >
        No price
        <span className="sr-only">: {reason}</span>
      </span>
    </Tooltip>
  );
}

function PicksSection({
  board, colors, onPrefill,
}: {
  board: FinanceBoard;
  colors: ThemeColors;
  onPrefill: (draft: TradeDraft) => void;
}) {
  const approved = board.dailyPick?.ticker ?? null;
  const ranked = sortPicks(board.picks, approved);
  const [showAll, setShowAll] = useState(false);
  const visible = showAll ? ranked : ranked.slice(0, PICKS_PREVIEW);
  const hidden = ranked.length - visible.length;

  return (
    <Card colors={colors} testId="finance-picks-card" solid>
      <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'baseline', gap: space.md, marginBottom: space.md }}>
        <SectionTitle colors={colors}>Picks</SectionTitle>
        {/* A bare agent name is not a label — it says who, never what pressing
            it does. The app already gets this right elsewhere ("Security — from
            the Guard"), so the cross-link takes a verb and names its
            destination. */}
        <Tooltip content="Open the World view, where the Financier's panel lives">
          <Button
            colors={colors}
            size="regular"
            type="button"
            data-testid="picks-world-link"
            onClick={() => useCommandCenter.getState().focusWorldAgent('financier')}
          >
            View in World
          </Button>
        </Tooltip>
      </div>
      {/* The old caption said "your universe" even when the user had added
          nothing — in that case every row is the scanner's own ranking, so say
          so. The second line is the pipeline in one sentence: it is the only
          place the words on the tags below get defined.

          The badge sentence names the badge's own words. It used to say "Gold
          means…", which described the mark by its colour — across three themes,
          on a tag that has said "Agent approved" in words since it was
          rewritten. Naming a control by a colour only works for readers who see
          that colour the same way, and only until the colour changes. */}
      <p style={{ ...type.caption, color: colors.textMuted, margin: '0 0 4px' }} data-testid="picks-caption">
        {(board.pickerUniverse?.length ?? 0) > 0
          ? 'Your tickers plus the scanner’s own ranking, priced from Yahoo.'
          : 'The scanner’s own ranking — you haven’t added tickers of your own yet.'}
        {' '}An “Agent approved” tag means the Financier approved that pick.
      </p>
      <p style={{ ...type.caption, color: colors.textMuted, margin: '0 0 10px', opacity: 0.85 }} data-testid="picks-legend">
        How a name gets here: scanner ranks it {'→'} Yahoo prices it {'→'} a
        significance check asks whether the signal is real {'→'} the Financier
        picks at most one. Names that fail the check stay listed and are tagged
        “filtered” {'—'} click a tag to read why.
      </p>
      {ranked.length === 0 ? (
        <p style={{ ...type.small, color: colors.textMuted, margin: 0 }}>
          {(board.pickerUniverse?.length ?? 0) === 0 && !(board.pickerUniverseCount)
            ? 'Add tickers of your own, or run a scan.'
            : 'No picks this cycle.'}
        </p>
      ) : (
        <div style={{ display: 'flex', flexDirection: 'column' }}>
          {visible.map((p) => (
            <PickRow
              key={p.ticker}
              pick={p}
              approved={pickIsApproved(p.ticker, approved)}
              colors={colors}
              onPrefill={onPrefill}
            />
          ))}
          {hidden > 0 && (
            <Button
              colors={colors}
              size="regular"
              type="button"
              style={{ alignSelf: 'flex-start', marginTop: space.md }}
              onClick={() => setShowAll(true)}
            >
              Show {hidden} more
            </Button>
          )}
        </div>
      )}
    </Card>
  );
}

function PickRow({
  pick, approved, colors, onPrefill,
}: {
  pick: ValidatedPick;
  approved: boolean;
  colors: ThemeColors;
  onPrefill: (draft: TradeDraft) => void;
}) {
  const money = useMoney();
  const { reduceMotion } = useTheme();
  const [open, setOpen] = useState(approved);
  const loop = pick.loop;
  const yahoo = pick.quote?.price ?? null;
  const mark = yahoo ?? pick.pickerPrice ?? null;
  const rowId = `pick-detail-${pick.ticker.replace(/[^A-Za-z0-9]/g, '-')}`;
  return (
    <article
      data-testid="pick-row"
      data-approved={approved ? 'true' : 'false'}
      style={{
        borderTop: `1px solid ${colors.border}`,
        padding: '8px 0',
      }}
    >
      <div style={{ display: 'flex', gap: space.md, flexWrap: 'wrap', alignItems: 'baseline' }}>
        {/* Both controls on this row were introduced in the same commit series
            as the Button primitive and neither used it, so pressing either one
            looked identical to not pressing it — an inline `style` cannot
            express :hover or :active at all. They are disclosure toggles, not
            actions: there is nothing to await, so what they need from the
            primitive is its feedback, not its pending/success machinery. They
            take the shared `.pa-btn` interaction rules and keep the
            aria-expanded / aria-controls pairing that describes what they
            actually do. */}
        <button
          type="button"
          className="pa-btn"
          aria-expanded={open}
          aria-controls={rowId}
          onClick={() => setOpen((v) => !v)}
          style={{
            '--pa-btn-bg-hover': colors.surfaceHi,
            '--pa-btn-pad': '2px 4px',
            '--pa-btn-radius': `${radius.sm}px`,
            fontFamily: font.body,
            fontSize: 'inherit',
            color: colors.text,
            gap: space.md,
            alignItems: 'baseline',
            justifyContent: 'flex-start',
            flex: 1,
            minWidth: 0,
            textAlign: 'left',
            marginLeft: -4,
          } as CSSProperties}
        >
          {/* Nothing said this row opened. A chevron is the cheapest way to
              say it, and it rotates so open/closed reads at a glance. */}
          <span
            aria-hidden="true"
            style={{
              ...type.micro,
              color: colors.textMuted,
              display: 'inline-block',
              transform: open ? 'rotate(90deg)' : 'none',
              // A disclosure toggle is a control-state change, not a hover
              // ripple — D9's snappy spring (bounce ~0.15) is the one built
              // for exactly this, not the plain ease.out curve.
              transition: reduceMotion ? 'none' : `transform ${duration.snappy}ms ${ease.snappy}`,
            }}
          >
            ▸
          </span>
          <strong style={{ fontSize: textSize.small, fontWeight: 600 }}>{pick.ticker}</strong>
          {pick.companyName && (
            <span style={{ ...type.caption, color: colors.textMuted, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
              {pick.companyName}
            </span>
          )}
        </button>
        {approved && (
          <Tooltip content={GLOSSARY.financierApproved}>
            <span tabIndex={0}>
              <span
                data-testid="pick-financier-badge"
                style={{
                  ...type.micro,
                  color: inkOnTrim(AGENT_TRIM.financier),
                  background: AGENT_TRIM.financier,
                  fontWeight: 700,
                  padding: `${space.xxs}px ${space.sm}px`,
                  borderRadius: radius.pill,
                }}
              >
                Agent Approved
              </span>
            </span>
          </Tooltip>
        )}
        {loop && (
          // The tag IS the affordance: the reason it names is one click away,
          // and hovering shows the whole thing without a click at all.
          //
          // Quiet, because on a normal cycle nearly every row is filtered.
          // The tag was a filled danger pill carrying a per-row phrase, so a
          // list of fifteen read as a wall of fifteen alerts of ragged widths
          // — and the column stopped saying anything, least of all which row
          // was different. The common case is now a dim hairline of a uniform
          // width, and the emphasis budget goes where the news is: the rare
          // name that passed keeps the filled mark, and the Financier's
          // approval above it stays the one loud thing in the row.
          <Chip
            kind="link"
            tone={loop.passed ? 'success' : 'danger'}
            quiet={!loop.passed}
            expanded={open}
            controls={rowId}
            title={loopTagTitle(loop)}
            data-testid="pick-loop-tag"
            onClick={() => setOpen((v) => !v)}
            style={{ gap: space.xs }}
          >
            {loopTagLabel(loop)}
            {!loop.passed && <span aria-hidden="true" style={{ opacity: 0.7 }}>ⓘ</span>}
          </Chip>
        )}
        <span style={{ ...type.caption, color: colors.textMuted, ...tabularNums }}>
          {money.fmt(yahoo ?? pick.pickerPrice, { source: pick.quote?.currency })}
        </span>
        <Button
          colors={colors}
          size="regular"
          type="button"
          onClick={() => onPrefill({
            ticker: pick.ticker,
            company: pick.companyName ?? pick.ticker,
            date: todayIso(),
            price: mark != null ? String(mark) : '',
            shares: '',
            notes: pick.reason ? `Picker: ${pick.reason}` : '',
            exitDate: '',
            exitPrice: '',
            editingId: null,
            source: null,
          })}
        >
          Prefill
        </Button>
      </div>
      <Expand open={open}>
<div id={rowId} style={{ ...type.caption, color: colors.textMuted, marginTop: space.sm, display: 'flex', flexDirection: 'column', gap: space.xs }}>
          <div style={{ display: 'flex', gap: space.xl, flexWrap: 'wrap', ...tabularNums }}>
            <span>Scan {money.fmt(pick.pickerPrice)}</span>
            <span>Yahoo {pick.quoteError ? pick.quoteError : money.fmt(yahoo, { source: pick.quote?.currency })}</span>
            <span>RSI {pick.pickerRsi != null ? pick.pickerRsi.toFixed(1) : '—'}</span>
            {pick.score != null && <span>Score {pick.score.toFixed(1)}</span>}
          </div>
          {pick.reason && <p style={{ margin: 0 }}>{pick.reason}</p>}
          {loop && (
            <p style={{ margin: 0 }} data-testid="pick-loop-detail">
              {loop.kills.length > 0
                ? `Why it was filtered: ${loop.kills.join('; ')}. `
                : 'Passed the significance check. '}
              {/* Two borrowed terms, defined where they appear. They were bare
                  chrome: a reader who does not already know what an ICIR is
                  learns nothing from a number beside it, and the number is
                  precisely what the filter above it acted on. */}
              <span style={{ opacity: 0.75 }} data-testid="pick-loop-metrics">
                <Tooltip content={GLOSSARY.icir}>
                  <span tabIndex={0}>
                    <span style={{ cursor: 'help', borderBottom: `1px dotted ${colors.border}` }}>
                      ICIR
                    </span>
                  </span>
                </Tooltip>
                {' '}{fmtNum(loop.icir)} ·{' '}
                <Tooltip content={GLOSSARY.halfLife}>
                  <span tabIndex={0}>
                    <span style={{ cursor: 'help', borderBottom: `1px dotted ${colors.border}` }}>
                      half-life
                    </span>
                  </span>
                </Tooltip>
                {' '}{loop.halfLifeDays != null ? `${loop.halfLifeDays.toFixed(1)}d` : '—'}
              </span>
            </p>
          )}
        </div>
</Expand>
    </article>
  );
}

function fmtNum(n: number | null | undefined): string {
  if (n == null || Number.isNaN(n)) return '—';
  return n.toFixed(2);
}

function HouseholdSection({
  household, colors, busy, mutate, setError,
}: {
  household: HouseholdView;
  colors: ThemeColors;
  busy: boolean;
  mutate: (fn: () => Promise<unknown>) => Promise<boolean>;
  setError: (s: string | null) => void;
}) {
  const money = useMoney();
  const { reduceMotion } = useTheme();
  const fileRef = useRef<HTMLInputElement>(null);
  const [hint, setHint] = useState<string | null>(null);
  const [dragOver, setDragOver] = useState(false);
  const [openCategory, setOpenCategory] = useState<string | null>(null);
  const { rootRef, run } = useFlipDisclosure<HTMLDivElement>();

  const onFiles = (files: FileList | File[]) => {
    const file = Array.from(files)[0];
    if (!file) return;
    setHint(`Reading ${file.name}…`);
    void mutate(async () => {
      try {
        const res = await uploadFinanceStatement(file);
        setHint(`Imported ${res.inserted} of ${res.parsed} lines from ${res.sourceFile}${res.ocrUsed ? ' (OCR)' : ''}.`);
        setError(null);
      } catch (e) {
        const msg = e instanceof Error ? e.message : String(e);
        setHint(msg);
        throw e;
      }
    });
  };

  // Nothing imported is not the same as spending nothing: CA$0.00 would read
  // as a measured zero, so the figures say "—" until there is something to
  // measure (QA 2026-09-24).
  const noData = household.recent.length === 0;
  const spendSeries = dailySpend(household.recent);
  // Rows that arrive after the first list enter once; the first read, a poll
  // that returns the same lines and a remount enter nothing.
  const entering = useEnteringIds('finance-household-lines', household.recent.map(t => t.id));
  const span = spendSpan(household.recent);
  const peak = spendSeries.length > 0 ? Math.max(...spendSeries) : 0;

  const dropZone = (
    <div
      onDragOver={(e) => { e.preventDefault(); setDragOver(true); }}
      onDragLeave={() => setDragOver(false)}
      onDrop={(e) => {
        e.preventDefault();
        setDragOver(false);
        if (e.dataTransfer.files.length) onFiles(e.dataTransfer.files);
      }}
      style={{
        border: `1px dashed ${dragOver ? colors.cyan : colors.border}`,
        borderRadius: radius.md,
        padding: noData ? `${space.xl}px ${space.xxl}px` : `${space.sm}px ${space.lg}px`,
        transition: reduceMotion ? 'none' : `border-color ${duration.fast}ms ${ease.out}`,
        display: 'flex', alignItems: 'center', gap: space.lg, flexWrap: 'wrap',
      }}
    >
      <span style={{ ...type.small, color: colors.textMuted }}>
        {noData ? 'Drop a CSV, OFX, QFX, or a PDF/screenshot' : 'Drop another statement'}
      </span>
      <Button colors={colors} size="regular" type="button" variant={noData ? 'primary' : 'ghost'} disabled={busy} onClick={() => fileRef.current?.click()}>
        {noData ? 'Choose file' : 'Add statement'}
      </Button>
      <input
        ref={fileRef}
        type="file"
        hidden
        accept=".csv,.ofx,.qfx,.pdf,.png,.jpg,.jpeg,.webp,.txt"
        onChange={(e) => {
          if (e.target.files?.length) onFiles(e.target.files);
          e.target.value = '';
        }}
      />
      {hint && <p role="status" style={{ ...type.caption, color: colors.textMuted, margin: 0, flexBasis: '100%' }}>{hint}</p>}
    </div>
  );

  return (
    <div ref={rootRef} style={{ display: 'flex', flexDirection: 'column', gap: space.xl }}>
      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: space.lg, flexWrap: 'wrap' }}>
        <SectionTitle colors={colors}>Household</SectionTitle>
        {!noData && (
          <div style={{ display: 'flex', alignItems: 'center', gap: space.md, flexWrap: 'wrap' }}>
            <AskAriaButton
              subject="household spending"
              question={`Look at my household spending: ${money.fmt(household.forecast.spend90d)} across ${household.forecast.daysUsed} days of statements, about ${money.fmt(household.forecast.runRate30d)} a month at that pace. What stands out?`}
            />
            {dropZone}
          </div>
        )}
      </div>
      <div data-flip style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fit, minmax(200px, 1fr))', gap: space.xl }}>
        {/* Both run-rates are the same daily average x 30 and x 90 (the hub's own
            arithmetic), so there is no trend to chart between them: no delta chip. */}
        <HeroStat
          colors={colors}
          label="30-day run-rate"
          value={noData ? '—' : money.fmt(household.forecast.runRate30d)}
          caption={noData ? undefined : `A month at your average pace over ${household.forecast.daysUsed} days of statements`}
          series={spendSeries}
          seriesLabel={span ? `Daily spend, ${span.from} to ${span.to}` : 'Daily spend across the imported window'}
          seriesCaption={span ? (
            <span data-testid="finance-spark-caption">
              Daily spend on days with a statement line, {span.from} – {span.to}. Points are not evenly dated: the line shows shape, not scale. Highest day: {money.fmt(peak)}.
            </span>
          ) : undefined}
          seriesColor={colors.textMuted}
          style={{ gridColumn: 'span 2', minWidth: 'min(100%, 320px)' }}
        />
        <HeroStat colors={colors} label="90-day run-rate" value={noData ? '—' : money.fmt(household.forecast.runRate90d)}
          caption={noData ? undefined : 'Three months at that same average pace'} />
        <HeroStat colors={colors} label="Spent (window)" value={noData ? '—' : money.fmt(household.forecast.spend90d)}
          caption={noData ? undefined : `Everything spent across ${household.forecast.daysUsed} days of statements`} />
      </div>
      {noData && (
        <Slab style={{ textAlign: 'center', padding: space.huge, display: 'flex', flexDirection: 'column', alignItems: 'center', gap: space.md }}>
          <FiUploadCloud size={28} aria-hidden="true" style={{ color: colors.textMuted }} />
          <p style={{ ...type.body, margin: 0, color: colors.text }}>No imported transactions yet.</p>
          <p style={{ ...type.caption, margin: 0, color: colors.textMuted }}>Add a statement and the run-rate, pace and categories fill in.</p>
          <div style={{ width: '100%', maxWidth: 560, marginTop: space.md }}>{dropZone}</div>
        </Slab>
      )}
      {household.forecast.byCategory.length > 0 && (
        <CategoryBreakdown
          categories={household.forecast.byCategory}
          recent={household.recent}
          daysUsed={household.forecast.daysUsed}
          open={openCategory}
          onToggle={(c) => run(() => setOpenCategory(cur => (cur === c ? null : c)))}
          colors={colors}
          fmt={(n) => money.fmt(n)}
          signed={(n) => money.signed(n)}
        />
      )}
      {!noData && (
        <div data-flip>
        <SolidPlane tone="surface" padding={space.xxl}>
          <table style={tableStyle()}>
            <thead>
              <tr>
                <th style={th(colors)}>Date</th>
                <th style={th(colors)}>Payee</th>
                <th style={{ ...th(colors), textAlign: 'right' }}>Amount</th>
                <th style={th(colors)}>Category</th>
              </tr>
            </thead>
            <tbody>
              {household.recent.map((t) => (
                <tr key={t.id} className={entering.has(t.id) ? 'pa-row-in' : undefined} data-testid={entering.has(t.id) ? 'finance-new-row' : undefined}>
                  <td style={{ ...td(colors), ...tabularNums, color: colors.textMuted }}>{t.date}</td>
                  <td style={td(colors)}>{t.payee}</td>
                  <td style={{ ...td(colors), textAlign: 'right', ...tabularNums, color: toneFor(t.amount, colors) }}>
                    <ChangedValue text={money.signed(t.amount)} />
                  </td>
                  <td style={td(colors)}>
                    <Select
                      value={t.category}
                      disabled={busy}
                      onChange={(e) => void mutate(() =>
                        apiFetch(`/api/finance/transactions/${encodeURIComponent(t.id)}`, {
                          method: 'PATCH',
                          headers: { 'Content-Type': 'application/json' },
                          body: JSON.stringify({ category: e.target.value }),
                        }),
                      )}
                      wrapperStyle={FIELD_MIN}
                    >
                      {CATEGORIES.map((c) => (
                        <option key={c} value={c}>{c}</option>
                      ))}
                    </Select>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </SolidPlane>
        </div>
      )}
    </div>
  );
}

/** The first and last day the spend line covers, as the dates the lines carry. */
function spendSpan(recent: Transaction[]): { from: string; to: string; days: number } | null {
  const dates = [...new Set(recent.map(t => t.date))].sort();
  if (dates.length < 2) return null;
  const a = Date.parse(dates[0]); const b = Date.parse(dates[dates.length - 1]);
  const days = Number.isFinite(a) && Number.isFinite(b) ? Math.round((b - a) / 86_400_000) + 1 : dates.length;
  return { from: dates[0], to: dates[dates.length - 1], days };
}

/** Daily spend over the imported transactions, oldest first. Expenses are the
 *  negative amounts; a statement with none negative is read by magnitude. */
function dailySpend(recent: Transaction[]): number[] {
  const anyNeg = recent.some((t) => t.amount < 0);
  const byDay = new Map<string, number>();
  for (const t of recent) {
    const v = anyNeg ? (t.amount < 0 ? -t.amount : 0) : Math.abs(t.amount);
    byDay.set(t.date, (byDay.get(t.date) ?? 0) + v);
  }
  return [...byDay.entries()].sort(([a], [b]) => (a < b ? -1 : 1)).map(([, v]) => v);
}

function WatchlistSection({
  board, colors, busy, mutate,
}: {
  board: FinanceBoard;
  colors: ThemeColors;
  busy: boolean;
  mutate: (fn: () => Promise<unknown>) => Promise<boolean>;
}) {
  const money = useMoney();
  const [symbol, setSymbol] = useState('');
  const [label, setLabel] = useState('');

  const onAdd = (e: FormEvent) => {
    e.preventDefault();
    const s = symbol.trim();
    if (!s) return;
    void mutate(async () => {
      await apiFetch('/api/finance/watchlist', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ symbol: s, label: label.trim() || undefined }),
      });
      setSymbol('');
      setLabel('');
    });
  };

  return (
    <Card colors={colors} solid>
      <SectionTitle colors={colors}>Watchlist</SectionTitle>
      {board.watchlist.length === 0 && (
        <p style={{ ...type.small, color: colors.textMuted, margin: '0 0 12px' }}>
          Empty. Add a ticker.
        </p>
      )}
      {board.watchlist.length > 0 && (
        <table style={tableStyle()}>
          <thead>
            <tr>
              <th style={th(colors)}>Symbol</th>
              <th style={{ ...th(colors), textAlign: 'right' }}>Price</th>
              <th style={th(colors)} />
            </tr>
          </thead>
          <tbody>
            {board.watchlist.map((row) => {
              const q = row.quote;
              return (
                <tr key={row.id}>
                  <td style={td(colors)}>
                    <div style={{ fontWeight: 600 }}>{row.symbol}</div>
                    <div style={{ ...type.caption, color: colors.textMuted }}>{row.label || q?.name || ''}</div>
                  </td>
                  <td style={{ ...td(colors), textAlign: 'right', ...tabularNums }}>
                    {row.quoteError ? (
                      <NoPrice reason={row.quoteError} colors={colors} />
                    ) : (
                      <>
                        <div>{money.fmt(q?.price, { source: q?.currency })}</div>
                        <div style={{ ...type.caption, color: toneFor(q?.change ?? null, colors) }}>
                          {money.pct(q?.changePercent)}
                        </div>
                      </>
                    )}
                  </td>
                  <td style={{ ...td(colors), textAlign: 'right' }}>
                    <Button
                      colors={colors}
                      size="regular"
                      type="button"
                      disabled={busy}
                      flashSuccess={false}
                      onClick={() => mutate(() =>
                        apiFetch(`/api/finance/watchlist/${encodeURIComponent(row.symbol)}`, { method: 'DELETE' }),
                      )}
                    >
                      Remove
                    </Button>
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      )}
      {/* One row: ticker, name and Add together read as one action. Each
          input shrinks before the row wraps, and Add never shrinks — a
          disabled Add crammed onto its own line under two full-width inputs
          (QA 2026-09-25) read as a text link rather than the row's control. */}
      <form onSubmit={onAdd} style={{ display: 'flex', gap: space.md, marginTop: space.xl }}>
        <TextField value={symbol} onChange={(e) => setSymbol(e.target.value)} placeholder="AAPL" aria-label="Watchlist symbol" style={{ flex: '1 1 80px', minWidth: 0 }} />
        <TextField value={label} onChange={(e) => setLabel(e.target.value)} placeholder="Name" aria-label="Watchlist name" style={{ flex: '1 1 80px', minWidth: 0 }} />
        <Button colors={colors} size="regular" type="submit" pending={busy} disabled={busy || !symbol.trim()} style={{ flexShrink: 0 }}>Add</Button>
      </form>
    </Card>
  );
}

function NotesSection({
  board, colors, busy, mutate,
}: {
  board: FinanceBoard;
  colors: ThemeColors;
  busy: boolean;
  mutate: (fn: () => Promise<unknown>) => Promise<boolean>;
}) {
  const [title, setTitle] = useState('');
  const [body, setBody] = useState('');
  const [symbol, setSymbol] = useState('');

  const onAdd = (e: FormEvent) => {
    e.preventDefault();
    void mutate(async () => {
      await apiFetch('/api/finance/notes', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ title, body, symbol: symbol.trim() || undefined }),
      });
      setTitle('');
      setBody('');
      setSymbol('');
    });
  };

  return (
    <Card colors={colors} solid>
      <SectionTitle colors={colors}>Notes</SectionTitle>
      <div style={{ display: 'flex', flexDirection: 'column', gap: space.lg }}>
        {board.notes.map((n) => (
          <div key={n.id} style={{ borderBottom: `1px solid ${colors.border}`, paddingBottom: space.lg }}>
            <div style={{ display: 'flex', justifyContent: 'space-between', gap: space.xl }}>
              <div>
                <span style={{ fontWeight: 600 }}>{n.title}</span>
                {n.symbol && <span style={{ ...type.caption, color: colors.textMuted, marginLeft: space.md }}>{n.symbol}</span>}
              </div>
              <Button
                colors={colors}
                size="regular"
                type="button"
                disabled={busy}
                flashSuccess={false}
                onClick={() => mutate(() =>
                  apiFetch(`/api/finance/notes/${encodeURIComponent(n.id)}`, { method: 'DELETE' }),
                )}
              >
                Delete
              </Button>
            </div>
            <p style={{ ...type.small, margin: '6px 0 0', whiteSpace: 'pre-wrap', color: colors.textMuted }}>{n.body}</p>
          </div>
        ))}
      </div>
      <form onSubmit={onAdd} style={{ display: 'flex', flexDirection: 'column', gap: space.md, marginTop: space.xl }}>
        <div style={{ display: 'flex', gap: space.md, flexWrap: 'wrap' }}>
          <TextField value={title} onChange={(e) => setTitle(e.target.value)} placeholder="Title" aria-label="Note title" style={FIELD_MIN} required />
          <TextField value={symbol} onChange={(e) => setSymbol(e.target.value)} placeholder="Ticker" aria-label="Note ticker" style={FIELD_MIN} />
        </div>
        <TextArea value={body} onChange={(e) => setBody(e.target.value)} placeholder="Observation — not a recommendation" aria-label="Note" style={{ ...FIELD_MIN, minHeight: 64 }} required />
        <Button colors={colors} size="regular" type="submit" pending={busy} disabled={busy} style={{ alignSelf: 'flex-start' }}>Add note</Button>
      </form>
    </Card>
  );
}

function Card({
  children, colors, warn, testId, solid,
}: {
  children: ReactNode;
  colors: ThemeColors;
  warn?: boolean;
  testId?: string;
  /** A reading surface (a table, a long list, a form): a SolidPlane, not glass. */
  solid?: boolean;
}) {
  const edge = warn ? `1px solid ${warnFill(colors.warning, 0.45)}` : undefined;
  if (solid) {
    return (
      <SolidPlane as="section" tone="surface" padding={space.xxl} data-testid={testId}
        style={edge ? { border: edge } : undefined}>
        {children}
      </SolidPlane>
    );
  }
  return (
    <section
      {...cardAttrs}
      data-testid={testId}
      style={{
        ...cardSurface(colors),
        ...(edge ? { border: edge } : {}),
        padding: space.xxl,
        overflow: 'hidden',
        minWidth: 0,
      }}
    >
      {children}
    </section>
  );
}

function Hero({ colors, value, tone }: { colors: ThemeColors; value: string; tone?: string }) {
  return (
    <div style={{
      fontFamily: font.display,
      fontSize: 19,
      fontWeight: 600,
      lineHeight: 1.15,
      letterSpacing: '-0.015em',
      ...tabularNums,
      color: tone ?? colors.text,
      marginTop: space.xxs,
    }}
    >
      {value}
    </div>
  );
}

function Mini({
  colors, label, value, tone, large,
}: {
  colors: ThemeColors;
  label: string;
  value: string;
  tone?: string;
  large?: boolean;
}) {
  return (
    <div>
      <div style={{ ...type.label, color: colors.textMuted }}>{label}</div>
      <div style={{ ...(large ? type.heading : type.body), ...tabularNums, color: tone ?? colors.text, marginTop: space.xxs }}>
        <ChangedValue text={value} />
      </div>
    </div>
  );
}

function Eyebrow({ children, colors }: { children: string; colors: ThemeColors }) {
  return <div style={{ ...type.label, color: colors.textMuted }}>{children}</div>;
}

function Field({
  colors, label, children, wide,
}: {
  colors: ThemeColors;
  label: string;
  children: ReactNode;
  wide?: boolean;
}) {
  return (
    <label style={{ display: 'flex', flexDirection: 'column', gap: space.xs, minWidth: wide ? 220 : 110, flex: wide ? 1 : undefined }}>
      <span style={{ ...type.label, color: colors.textMuted }}>{label}</span>
      {children}
    </label>
  );
}

function SectionTitle({ children, colors }: { children: string; colors: ThemeColors }) {
  return (
    <h2 style={{
      fontSize: textSize.micro,
      fontWeight: 600,
      color: colors.textMuted,
      margin: 0,
    }}
    >
      {children}
    </h2>
  );
}

function warnFill(hex: string, a = 0.12): string {
  if (hex.startsWith('rgba')) return hex;
  const h = hex.replace('#', '');
  const n = parseInt(h.length === 3 ? h.split('').map((c) => c + c).join('') : h, 16);
  const r = (n >> 16) & 255;
  const g = (n >> 8) & 255;
  const b = n & 255;
  return `rgba(${r},${g},${b},${a})`;
}

/** The lots table's narrowest readable width, in px.
 *
 *  QA 2026-09-20 with the chat dock open: `tableLayout: fixed` shrank the
 *  columns until the mark ran into the P&L ("CA$196.7" over "CA$1,405.88").
 *  Every cell here is a number that must not be clipped or overlapped, so
 *  below this the wrapper scrolls instead. */
export const LOTS_TABLE_MIN_WIDTH = 520;
/** The SHARES header (wider than a four-digit count) plus the gutter. */
const LOTS_SHARES_COL = 62;
/** `77.4` plus the gutter. */
const LOTS_RSI_COL = 42;
/** A signed, converted P&L (`+CA$1,926.06`, bold) plus the gutter. */
const LOTS_PNL_COL = 112;
/** Edit / Close / Remove at compact padding on one line (QA 2026-09-24). */
const LOTS_ACTIONS_COL = 144;

function tableStyle(): CSSProperties {
  return { width: '100%', borderCollapse: 'collapse', fontFamily: font.body };
}
function th(colors: ThemeColors): CSSProperties {
  return { ...type.label, textAlign: 'left', color: colors.textMuted, padding: '6px 10px 8px 0', borderBottom: `1px solid ${colors.border}` };
}
function td(colors: ThemeColors): CSSProperties {
  return { ...type.body, padding: '10px 10px 10px 0', borderBottom: `1px solid ${colors.border}`, verticalAlign: 'top' };
}
/** C6: every field here is the Field primitive (24px, 13px, rim, hover rim,
 *  the global ring hard on its edge) — the hand-set `inputStyle()` box (a
 *  14px, 1px-bordered recipe) is retired. What it carried for layout stays:
 *  a field never narrower than this. */
const FIELD_MIN: CSSProperties = { minWidth: 100 };

