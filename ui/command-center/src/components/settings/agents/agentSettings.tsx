import { LibrarianAwaiting } from './LibrarianAwaiting';
/**
 * Per-agent settings, at the agent (J8 / C7).
 *
 * The Guard's switch and cadence, the Watcher's teaching keys and the
 * Librarian's schedule all lived under **Models**, because each of them names
 * a model — which is true of nearly everything in this app. The result was
 * that "where do I turn off the Guard" had three right answers and none of
 * them was the Guard's own page.
 *
 * Canonical home is **Agents**: the Guard *is* an agent, and so are the other
 * two. Models keeps only its stated purpose — which brain answers which job —
 * and the places that used to host these now carry an "Open Agents →" link,
 * the redirect convention Settings already uses.
 *
 * Each block owns its own reads and writes, so a block is a drop-in for one
 * agent's detail pane and nothing has to be threaded through the roster.
 */

import { useEffect, useRef, useState, type CSSProperties } from 'react';
import { Details, Row, Section, Block, ModelStateBadge } from '../atoms';
import { Select, TextField } from '../../common/Field';
import { Button } from '../../common/Button';
import { Toggle } from '../../common/Toggle';
import { font, space, textSize } from '../../../styles/tokens';
import { useTheme } from '../../../styles/useTheme';
import { api, type CouncilMembers, type CouncilSeat } from '../../../lib/api';
import { conciergePreconditionCopy, gmailTokenPresent, type IntegrationStatus } from '../workerGates';

/**
 * Which agents have a settings block here. Keyed by the agents-API id, which
 * is the id `AgentDetailPane` is routed on.
 *
 * `council` and `concierge` joined when Settings → Features was retired: the
 * board's six toggles were a SECOND writer of the same six `gate.config_key`s
 * the Agents page already writes, but two things on it were not duplicates —
 * the Council's seat list and the Concierge's Gmail precondition. Those came
 * here, to the agent each belongs to.
 */
export const AGENTS_WITH_SETTINGS = new Set(['strix', 'watcher', 'librarian', 'council', 'concierge']);

/** Layout for the Watcher's text fields; the look is the Field primitive's
 *  (C5 — was a hand-set box with its focus ring suppressed inline).
 *  A cap, not a width: a fixed 260 ran past a narrow row's edge. */
const FIELD_LAYOUT: CSSProperties = { width: '100%', maxWidth: 260 };

// ── The Guard ───────────────────────────────────────────────────────────────

/**
 * The sweep cadence and the scanner host. The on/off switch is NOT here — it
 * is `AgentEnableRow`, one row above, which is every agent's switch: two
 * switches for one `strix_enabled` key on one page would recreate the exact
 * problem this move exists to fix.
 */
export function GuardSweepSettings() {
  const { colors } = useTheme();
  const [hours, setHours] = useState<number | null>(null);
  const [saving, setSaving] = useState(false);
  const [dockerSsh, setDockerSsh] = useState<string | null | undefined>(undefined);
  const [hostError, setHostError] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let active = true;
    api.readConfig('strix_sweep_hours')
      .then(r => {
        const v = Number(r);
        if (active) setHours(r != null && Number.isInteger(v) && v >= 0 ? Math.max(1, Math.min(168, v)) : 24);
      })
      .catch(() => { if (active) setError('Could not read the sweep cadence.'); });
    api.readConfig('strix_docker_ssh')
      .then(r => { if (active) setDockerSsh(typeof r === 'string' ? r.trim() || null : null); })
      .catch(() => { if (active) setHostError('Could not read the scanner host.'); });
    return () => { active = false; };
  }, []);

  const save = (v: number) => {
    setSaving(true);
    setError(null);
    api.upsertConfig('strix_sweep_hours', v).then(() => setHours(v)).catch(err => {
      setError(`Couldn't save: ${err instanceof Error ? err.message : String(err)}`);
    }).finally(() => setSaving(false));
  };

  return (
    <Section
      title="Security sweeps"
      sub="Scans your own projects for security flaws and files a fix plan. Runs on your API credits, so the cadence below is a cost dial."
    >
      {error && (
        <div role="alert" style={{ fontSize: textSize.caption, color: colors.danger, padding: '4px 0 8px' }}>{error}</div>
      )}
      <Details summary="How this works">
        Born of the Strix pentest engine, the Guard scans ONE active project per sweep (rotating
        through them, least-recently-scanned first) and files a security report with a fix plan as
        a note on that project, plus a findings checklist on its Overview. Requires the external
        strix scanner and Docker — either locally, or on another host (set below as scanner host;
        this Mac rsyncs the project there and pulls the results back). A forwarded Docker socket is
        not enough. Changes apply within about 15 minutes; no restart needed.
      </Details>
      <Row label="Sweep every" hint="How often the Guard scans the next project in the rotation. Daily is the cost-effective default.">
        <Select
          value={hours ?? ''}
          disabled={hours === null || saving}
          data-testid="guard-sweep-hours"
          onChange={e => save(Number(e.target.value))}
          wrapperStyle={{ minWidth: 180 }}
        >
          {hours === null && <option value="">{error ? 'Unavailable' : 'Loading…'}</option>}
          {hours !== null && ![12, 24, 72, 168].includes(hours) && <option value={hours}>{hours} hours</option>}
          <option value={12}>12 hours</option>
          <option value={24}>24 hours (recommended)</option>
          <option value={72}>3 days</option>
          <option value={168}>Weekly</option>
        </Select>
      </Row>
      <Row
        label="Scanner host"
        hint={dockerSsh === undefined ? undefined : dockerSsh
          ? 'Docker and strix run on this machine. This Mac rsyncs the project there and pulls .strix back — a forwarded Docker socket is not enough.'
          : 'Unset: scans on this Mac, which needs local Docker and strix. Set strix_docker_ssh in ~/.permagent/config.yaml to scan on another host.'}
      >
        <span style={{ fontSize: textSize.caption, color: colors.text, fontFamily: font.mono }}>
          {hostError ?? (dockerSsh === undefined ? 'Reading…' : dockerSsh ?? 'this Mac')}
        </span>
      </Row>
    </Section>
  );
}

// ── The Watcher ─────────────────────────────────────────────────────────────

function WatcherTopicsField({ configKey, testId, placeholder }: {
  configKey: 'watcher_topics' | 'watcher_muted_subjects';
  testId: string;
  placeholder: string;
}) {
  const { colors } = useTheme();
  const [value, setValue] = useState('');
  const [persisted, setPersisted] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const busy = useRef(false);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    let active = true;
    api.readConfig(configKey)
      .then(raw => {
        if (!active) return;
        if (raw != null && (!Array.isArray(raw) || raw.some(item => typeof item !== 'string'))) {
          throw new Error('Invalid list');
        }
        const text = Array.isArray(raw) ? raw.join(', ') : '';
        setValue(text);
        setPersisted(text);
      })
      .catch(() => { if (active) setError('Could not read this list.'); });
    return () => { active = false; };
  }, [configKey]);

  const save = async () => {
    if (busy.current || persisted === null || value === persisted) return;
    const list = value.split(',').map(item => item.trim()).filter(Boolean);
    busy.current = true;
    setSaving(true);
    setError(null);
    try {
      await api.upsertConfig(configKey, list);
      const text = list.join(', ');
      setPersisted(text);
      setValue(text);
    } catch (err) {
      setError(`Couldn't save: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      busy.current = false;
      setSaving(false);
    }
  };

  return (
    <div style={FIELD_LAYOUT}>
      <TextField
        value={value}
        aria-label={configKey === 'watcher_topics' ? 'Topics to follow' : 'Muted subjects'}
        disabled={persisted === null}
        readOnly={saving}
        data-testid={testId}
        onChange={e => setValue(e.target.value)}
        onBlur={save}
        onKeyDown={e => { if (e.key === 'Enter') void save(); }}
        placeholder={placeholder}
        style={FIELD_LAYOUT}
      />
      {error && <div role="alert" style={{ fontSize: textSize.caption, color: colors.danger }}>{error}</div>}
    </div>
  );
}

/** Teachability keys: subjects to follow, subjects never to raise again. */
export function WatcherTopicSettings() {
  return (
    <Section
      title="Proactive nudges"
      sub="Reaches out at most about once a day with the one thing worth your attention. Teach it here: topics to follow, and subjects to never raise again."
    >
      <Details summary="How this works">
        News grounded in your active projects, or a memory thread that went quiet — at most one
        nudge a day, so it has to be genuinely worth your attention. Separately, it delivers the
        Financier's overbought sell signals on stocks you already hold (daily per symbol; this
        does not use up that one-nudge budget). Changes here apply at its next check; no restart
        needed.
      </Details>
      <Row label="Topics to follow" hint="Comma-separated. Treated as relevant by your say-so, alongside subjects inferred from your active projects.">
        <WatcherTopicsField configKey="watcher_topics" testId="watcher-topics" placeholder="e.g. local-first software, prediction markets" />
      </Row>
      <Row label="Muted subjects" hint="Comma-separated. The Watcher never nudges about these again.">
        <WatcherTopicsField configKey="watcher_muted_subjects" testId="watcher-muted" placeholder="e.g. crypto prices" />
      </Row>
    </Section>
  );
}

// ── The Librarian ───────────────────────────────────────────────────────────

export type LibSchedule = {
  enabled: boolean;
  start_time: string;
  duration_minutes: number;
  model: string;
  run_if_launched_in_window: boolean;
  pruning_enabled?: boolean;
};

export function nextRunText(sched: LibSchedule): string {
  if (!sched.enabled) return 'Disabled';
  const [h, m] = sched.start_time.split(':').map(Number);
  const now = new Date();
  const next = new Date(now);
  next.setHours(h, m, 0, 0);
  if (next <= now) next.setDate(next.getDate() + 1);
  const diff = next.getTime() - now.getTime();
  const hrs = Math.floor(diff / 3600000);
  const mins = Math.floor((diff % 3600000) / 60000);
  const ampm = h >= 12 ? 'PM' : 'AM';
  const h12 = h === 0 ? 12 : h > 12 ? h - 12 : h;
  const mStr = String(m).padStart(2, '0');
  if (hrs < 1) return `Next run: in ${mins}m (${h12}:${mStr} ${ampm})`;
  return `Next run: in ${hrs}h ${mins}m (${h12}:${mStr} ${ampm})`;
}

/** The nightly pass: when it runs, for how long, on which local model. */
export function LibrarianScheduleSettings({ onScheduleSaved }: { onScheduleSaved?: () => void } = {}) {
  const { colors } = useTheme();
  const [schedule, setSchedule] = useState<LibSchedule | null>(null);
  const [installed, setInstalled] = useState<string[] | null>(null);
  const [running, setRunning] = useState<string[]>([]);
  const [saving, setSaving] = useState(false);
  const scheduleWrite = useRef(false);
  const scheduleGeneration = useRef(0);
  const [scheduleError, setScheduleError] = useState<string | null>(null);
  const [runningNow, setRunningNow] = useState(false);
  const [runNotice, setRunNotice] = useState<string | null>(null);
  const [durationDraft, setDurationDraft] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  // Count pending context requests before the user opens the review list.
  const [reviewContext, setReviewContext] = useState(false);
  const [awaitingContext, setAwaitingContext] = useState<number | null>(null);

  useEffect(() => {
    let active = true;
    let statusGeneration = 0;
    const poll = () => {
      const statusRequest = ++statusGeneration;
      const statusCurrent = () => active && statusRequest === statusGeneration;
      if (!scheduleWrite.current) {
        const generation = ++scheduleGeneration.current;
        api.getLibrarianSchedule()
          .then(s => {
            if (!active || generation !== scheduleGeneration.current) return;
            setSchedule(s);
            setScheduleError(null);
          })
          .catch(() => {
            if (active && generation === scheduleGeneration.current) {
              setScheduleError('Could not read the Librarian schedule.');
            }
          });
      }
      api.getOllamaStatus()
        .then(s => {
          if (!statusCurrent()) return;
          setInstalled(s.reachable ? s.installed.map(m => m.name) : null);
          setRunning(s.reachable ? s.running.map(m => m.name) : []);
        })
        .catch(() => { if (statusCurrent()) { setInstalled(null); setRunning([]); } });
      api.getLibrarianStatus()
        .then(s => { if (statusCurrent()) setAwaitingContext(s.entities_awaiting_context ?? 0); })
        .catch(() => { if (statusCurrent()) setAwaitingContext(null); });
    };
    poll();
    const id = setInterval(poll, 8000);
    return () => { active = false; clearInterval(id); };
  }, []);

  const modelState = (name: string): 'running' | 'installed' | 'missing' | null => {
    if (installed === null) return null;
    if (running.some(m => m === name || m.startsWith(name + ':'))) return 'running';
    if (installed.some(m => m === name || m.startsWith(name + ':'))) return 'installed';
    return 'missing';
  };

  const change = async (patch: Partial<LibSchedule>) => {
    if (!schedule || scheduleWrite.current || scheduleError) return;
    scheduleWrite.current = true;
    ++scheduleGeneration.current;
    const prev = schedule;
    const next = { ...schedule, ...patch };
    setSchedule(next);
    setSaving(true);
    setError(null);
    try {
      const saved = await api.setLibrarianSchedule(next);
      setSchedule(saved);
      onScheduleSaved?.();
    } catch (err) {
      // Revert + surface: a swallowed catch left the panel showing a schedule
      // the daemon never persisted.
      setSchedule(prev);
      setError(`Couldn't save the Librarian schedule: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      scheduleWrite.current = false;
      setSaving(false);
    }
  };

  const runNow = async () => {
    setRunningNow(true);
    setRunNotice(null);
    setError(null);
    try {
      const result = await api.runLibrarianNow();
      if (result.status === 'already_running') {
        setRunNotice('The Librarian is already running.');
        return false;
      }
      setRunNotice('Librarian run requested.');
      return true;
    } catch (err) {
      setError(`Couldn't start the Librarian: ${err instanceof Error ? err.message : String(err)}`);
      return false;
    } finally {
      setRunningNow(false);
    }
  };

  if (!schedule) {
    return (
      <Section title="Schedule">
        <div style={{ fontSize: textSize.caption, color: colors.textDim }}>{scheduleError ?? 'Reading the schedule…'}</div>
      </Section>
    );
  }

  const currentModelState = modelState(schedule.model);
  const scheduleUnavailable = saving || !!scheduleError;
  return (
    <Section title="Schedule" sub="When the nightly pass runs, how long the model stays warm, and which local model it uses.">
      {error && (
        <div role="alert" style={{ fontSize: textSize.caption, color: colors.danger, padding: '4px 0 8px' }}>{error}</div>
      )}
      {scheduleError && <div role="alert" style={{ color: colors.danger }}>{scheduleError} Showing the last known schedule.</div>}
      <Row label="Enabled" hint="Run the Librarian on a daily schedule to describe memories.">
        <Toggle disabled={scheduleUnavailable} on={schedule.enabled} onChange={v => change({ enabled: v })} label="Nightly librarian pass" />
      </Row>
      {schedule.enabled && (
        <>
          <Row label="Start time" hint="Daily start time (24h). The Librarian model will warm-load at this time.">
            <TextField
              disabled={scheduleUnavailable}
              type="time"
              aria-label="Start time"
              value={schedule.start_time}
              onChange={e => { if (e.target.validity.valid && e.target.value) void change({ start_time: e.target.value }); }}
              style={{ minWidth: 120 }}
            />
          </Row>
          <Row label="Duration" hint="How long to keep the model loaded (minutes).">
            <TextField
              disabled={scheduleUnavailable}
              type="number"
              aria-label="Duration"
              min={15}
              max={720}
              value={durationDraft ?? schedule.duration_minutes}
              onChange={e => setDurationDraft(e.target.value)}
              onBlur={() => {
                if (durationDraft === null) return;
                setDurationDraft(null);
                const minutes = Number(durationDraft);
                if (Number.isInteger(minutes) && minutes >= 15 && minutes <= 720) {
                  if (minutes !== schedule.duration_minutes) void change({ duration_minutes: minutes });
                } else {
                  setError('Duration must be between 15 and 720 minutes.');
                }
              }}
              onKeyDown={e => { if (e.key === 'Enter') e.currentTarget.blur(); }}
              style={{ minWidth: 100 }}
            />
            <span style={{ fontSize: textSize.micro, color: colors.textDim, marginLeft: space.sm }}>min</span>
          </Row>
          <Row label="Model" hint="Model name used by the Librarian. Choices and status come from this daemon’s Ollama connection. A batch can run on another configured inference host.">
            <span style={{ fontSize: textSize.small, color: colors.text, display: 'flex', alignItems: 'center', gap: space.md }}>
              <Select
                wrapperStyle={{ minWidth: 160 }}
                disabled={scheduleUnavailable || installed === null}
                value={schedule.model}
                onChange={e => change({ model: e.target.value })}
              >
                {!installed?.includes(schedule.model) && (
                  <option value={schedule.model}>{schedule.model}</option>
                )}
                {installed?.map(name => <option key={name} value={name}>{name}</option>)}
              </Select>
              {currentModelState ? <ModelStateBadge state={currentModelState} /> : <span>Model status unavailable</span>}
            </span>
          </Row>
          <Row label="Nightly pruning" hint="Let the Librarian retire stale, low-signal memories during its window.">
            <Toggle disabled={scheduleUnavailable} on={schedule.pruning_enabled ?? false} onChange={v => change({ pruning_enabled: v })} />
          </Row>
          <Row label="Next run" hint={nextRunText(schedule)}>
            <span style={{ fontSize: textSize.caption, color: colors.textMuted }}>{nextRunText(schedule)}</span>
          </Row>
        </>
      )}
      {!!awaitingContext && (
        <Row
          label="Needs your input"
          hint="Answer the Librarian’s questions to help it understand the people and projects in your memories."
        >
          <span data-testid="librarian-awaiting-context" style={{ fontSize: textSize.caption, color: colors.warning }}>
            {awaitingContext} awaiting your context
          </span>
        </Row>
      )}
      <Row label="Needs your input" hint="Your answers become memories your agent can use.">
        <Button colors={colors} size="regular" onClick={() => setReviewContext(v => !v)}>{reviewContext ? 'Hide requests' : 'Review requests'}</Button>
      </Row>
      {reviewContext && <LibrarianAwaiting onCount={setAwaitingContext} />}
      <Row label="Run now" hint="Ask the daemon to start a batch using the configured inference route.">
        <Button size="large"
          colors={colors}
          onClick={runNow}
          disabled={runningNow || scheduleUnavailable}
          style={{
            '--pa-btn-bg': colors.cyanSoft,
            '--pa-btn-fg': runningNow ? colors.textDim : colors.accentText,
            '--pa-btn-border': colors.borderHi,
            '--pa-btn-border-hover': colors.cyan,
            '--pa-btn-bg-hover': colors.cyanSoft,
            '--pa-btn-bg-active': colors.cyanGlow,
            '--pa-btn-weight': 600,
            fontFamily: font.body,
          } as CSSProperties}
        >
          {runningNow ? 'Requesting…' : 'Run Librarian now'}
        </Button>
      </Row>
      {runNotice && <div role="status" style={{ fontSize: textSize.caption, color: colors.textMuted }}>{runNotice}</div>}
      {saving && <div style={{ fontSize: textSize.micro, color: colors.textDim, textAlign: 'right', padding: '4px 0' }}>Saving...</div>}
    </Section>
  );
}

// ── The Concierge ──────────────────────────────────────────────

/**
 * The Gmail precondition, from the retired Features board.
 *
 * It is not a setting and there is nothing here to switch: the Concierge's
 * switch is the gate row above, and the loop is simply inert until a token
 * exists. But "I turned it on and nothing happened" has exactly one cause, and
 * this row is the only place that says so. It says nothing about consent or
 * permission — read-only Gmail, drafts only, never sends.
 */
export function ConciergePrecondition() {
  const { colors } = useTheme();
  const [integrations, setIntegrations] = useState<IntegrationStatus[] | null>(null);
  /** The read FAILED. Distinct from "no token": a dead daemon must not tell the
   *  user to go and run a command they may not need. */
  const [unreadable, setUnreadable] = useState(false);

  useEffect(() => {
    let active = true;
    api.getIntegrations()
      .then(list => { if (active) { setIntegrations(list); setUnreadable(false); } })
      .catch(() => { if (active) setUnreadable(true); });
    return () => { active = false; };
  }, []);

  const token = gmailTokenPresent(integrations);
  return (
    <Section title="Mailbox" sub="The Concierge reads your Gmail inbox read-only on the local model, flags what needs you, and proposes an editable reply draft as a Decision-Inbox card. It can never send or change mail.">
      <Row label="Gmail" hint="Needed before the loop has anything to read. Without it the Concierge stays idle whether or not it is switched on.">
        <span
          data-testid="concierge-precondition"
          style={{
            fontSize: textSize.caption, fontFamily: font.body, lineHeight: 1.5,
            color: unreadable ? colors.danger : token === false ? colors.text : colors.textMuted,
          }}
        >
          {conciergePreconditionCopy(token, unreadable)}
        </span>
      </Row>
    </Section>
  );
}

// ── The Council ────────────────────────────────────────────────

function seatedSeats(members: CouncilMembers): CouncilSeat[] {
  return members.seats.filter(s => s.configured && !s.cli_or_acp);
}

/**
 * Who sits on the Council. Moved here verbatim from the retired Features board
 * — it is the Council's own configuration, not a feature switch, and it was
 * only on that board because the switch that reveals it was.
 */
export function CouncilSeatSettings() {
  const { colors } = useTheme();
  const [members, setMembers] = useState<CouncilMembers | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let active = true;
    api.getCouncilMembers()
      .then(m => { if (active) setMembers(m); })
      .catch(err => { if (active) setError(err instanceof Error ? err.message : String(err)); });
    return () => { active = false; };
  }, []);

  const toggle = (provider: string, seated: boolean) => {
    if (!members || saving) return;
    setSaving(true);
    const prev = members;
    const exclude = seated
      ? members.exclude.filter(p => p.toLowerCase() !== provider.toLowerCase())
      : [...members.exclude.filter(p => p.toLowerCase() !== provider.toLowerCase()), provider];
    const next: CouncilMembers = {
      ...members,
      exclude,
      seats: members.seats.map(s => (s.provider === provider ? { ...s, excluded: !seated } : s)),
    };
    setMembers(next);
    setError(null);
    api.putCouncilMembers(next.exclude)
      .then(saved => setMembers(saved))
      .catch(err => {
        setMembers(prev);
        setError(`Couldn't save seats: ${err instanceof Error ? err.message : String(err)}`);
      })
      .finally(() => setSaving(false));
  };

  const seats = members ? seatedSeats(members) : [];
  return (
    <Section
      title="Seats"
      sub="Every connected chat-completion provider sits on the Council unless you drop it here. Coding CLIs (Claude Code, Cursor, Codex) are workers, not debate seats. Unchecking a toy local model keeps it from spending a seat next to Claude."
    >
      {!members && !error && (
        <Block><span style={{ fontSize: textSize.caption, color: colors.textDim }}>Loading seats…</span></Block>
      )}
      {error && (
        <Block><span style={{ fontSize: textSize.caption, color: colors.danger }}>{error}</span></Block>
      )}
      {members && seats.length === 0 && (
        <Block>
          <span style={{ fontSize: textSize.caption, color: colors.textMuted, lineHeight: 1.5 }}>
            No connected chat providers. Connect a key under Settings → API keys, then they will appear here.
          </span>
        </Block>
      )}
      {seats.map(seat => {
        const on = !seat.excluded;
        return (
          <label
            key={seat.provider}
            data-testid={`council-seat-${seat.provider}`}
            style={{
              display: 'flex', alignItems: 'center', gap: space.lg,
              padding: `${space.xl}px ${space.xxl}px`,
              fontSize: textSize.small, color: colors.text, cursor: 'pointer',
            }}
          >
            <input type="checkbox" disabled={saving} checked={on} onChange={e => toggle(seat.provider, e.target.checked)} />
            <span style={{ flex: 1 }}>
              {seat.display_name}
              <span style={{ color: colors.textDim, marginLeft: space.md, fontFamily: font.body, fontSize: textSize.micro }}>
                {seat.model}
              </span>
            </span>
          </label>
        );
      })}
    </Section>
  );
}

/** The block for one agent, or nothing when that agent has no extra settings. */
export function AgentSettingsBlock({ agentId, onScheduleSaved }: { agentId: string; onScheduleSaved?: () => void }) {
  if (agentId === 'strix') return <GuardSweepSettings />;
  if (agentId === 'watcher') return <WatcherTopicSettings />;
  if (agentId === 'librarian') return <LibrarianScheduleSettings onScheduleSaved={onScheduleSaved} />;
  if (agentId === 'council') return <CouncilSeatSettings />;
  if (agentId === 'concierge') return <ConciergePrecondition />;
  return null;
}
