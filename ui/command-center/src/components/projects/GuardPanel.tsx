import { useCallback, useEffect, useState, type CSSProperties } from 'react';
import { font, radius, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { FilePickerInput, Select, TextField } from '../common/Field';
import {
  api,
  type GuardFinding,
  type GuardStatus,
  type GuardSummary,
  type GuardSarifImportResult,
  type GuardVerifyResult,
  isNativeDesktop,
} from '../../lib/api';
import { useCommandCenter, navigateToTool } from '../../lib/store';
import { plainText } from '../../lib/plainText';
import { Panel } from './Panel';
import { DetailModal } from '../common/DetailModal';
import type { Project } from './types';
import { guardFixDirective } from '../grow/guardFixDirective';
import { CODING_AGENTS, codingAgentById, codingAgentSelectLabel } from '../grow/codingAgents';
import { rememberedAgent } from '../grow/ActionCard';
import { Expand } from '../common/Expand';

/** C4/H1: the severity enum's display labels. A value outside the table is
 *  shown exactly as the server sent it — data is never re-cased. */
const SEVERITY_LABEL: Record<string, string> = { critical: 'Critical', high: 'High', medium: 'Medium', low: 'Low', info: 'Info' };

// The Guard's findings for one project, on GET /api/projects/{id}/guard.
// The Guard never edits code: a finding goes to a coding agent, the Guard
// checks the commit, and a rescan confirms. With no active findings the panel
// says WHY — off / never scanned / sweep did not finish / scanned clean —
// because silence used to read as "secure" whether or not the Guard had run.

export const DISMISS_MAX = 280;
const SHOWN = 8;
const SARIF_MAX_BYTES = 512 * 1024;

function formatDate(iso: string | null | undefined): string {
  if (!iso) return '';
  try {
    return new Date(iso).toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' });
  } catch {
    return iso;
  }
}

const clampLines = (n: number): CSSProperties => ({
  display: '-webkit-box', WebkitLineClamp: n, WebkitBoxOrient: 'vertical', overflow: 'hidden',
});

const statusOf = (f: GuardFinding): GuardStatus => f.status ?? 'open';
export const isClosed = (f: GuardFinding) => {
  const s = statusOf(f);
  return s === 'fixed' || s === 'dismissed';
};

/** Plain-language chip for a finding's state. */
export function statusLabel(f: GuardFinding, agentLabel?: (id: string) => string): string {
  switch (statusOf(f)) {
    case 'sent': {
      const who = f.sent_agent ? (agentLabel ? agentLabel(f.sent_agent) : f.sent_agent) : 'your coding agent';
      return `Sent to ${who}`;
    }
    case 'fix_committed': return 'Fix committed (waiting for rescan)';
    case 'not_seen': return 'Not seen in latest scan (unconfirmed)';
    case 'reopened': return 'Reopened';
    case 'fixed': return 'Fixed';
    case 'dismissed': return 'Dismissed';
    default: return 'Open';
  }
}

function passiveSourceErrorText(code: string): string {
  switch (code) {
    case 'report-unavailable': return 'Watched SARIF is missing or unreadable. Restore the file at the shown project-relative path or choose another report.';
    case 'report-too-large': return 'Watched SARIF is over 512 KB. Replace it with a smaller report.';
    case 'manifest-unavailable': return 'A referenced dependency manifest is missing or outside this project. Regenerate the report for this project.';
    case 'invalid-sarif': return 'Watched file is not a supported SARIF 2.1.0 report. Replace it with a valid report.';
    default: return 'The watched report could not be checked. Review the daemon log, then retry or remove this source.';
  }
}

const agentName = (id: string) => codingAgentById(id)?.label ?? id;

export function GuardPanel({ project, compact = false }: { project: Project; compact?: boolean }) {
  const [expanded, setExpanded] = useState(false);
  const { colors } = useTheme();
  const setPendingTerminalLaunch = useCommandCenter(s => s.setPendingTerminalLaunch);
  const [guard, setGuard] = useState<GuardSummary | null>(null);
  const [loadFailed, setLoadFailed] = useState(false);
  const [showClosed, setShowClosed] = useState(false);
  const [showAll, setShowAll] = useState(false);
  const [agentId, setAgentIdState] = useState<string>(() => rememberedAgent(project.id));
  const [busy, setBusy] = useState<string | null>(null);
  const [notice, setNotice] = useState<Record<string, string>>({});
  const [verifyResult, setVerifyResult] = useState<Record<string, GuardVerifyResult>>({});
  const [dismissing, setDismissing] = useState<string | null>(null);
  const [reason, setReason] = useState('');
  const [rescanNote, setRescanNote] = useState<string | null>(null);
  const [probing, setProbing] = useState(false);
  const [probeError, setProbeError] = useState<string | null>(null);
  const [importingSarif, setImportingSarif] = useState(false);
  const [sarifImportNote, setSarifImportNote] = useState<string | null>(null);
  const [passiveSourcePath, setPassiveSourcePath] = useState('');
  const [savingPassiveSource, setSavingPassiveSource] = useState(false);
  const [passiveSourceNote, setPassiveSourceNote] = useState<string | null>(null);
  const probeDependencies = async () => {
    setProbing(true); setProbeError(null);
    try {
      const result = await api.probeGuardDependencies();
      setGuard(current => current ? { ...current, service: result.service } : current);
    } catch {
      setProbeError('Could not check Guard dependencies. No scan was started.');
    } finally { setProbing(false); }
  };

  const setAgentId = (id: string) => {
    setAgentIdState(id);
    try { localStorage.setItem(`grow.sendAgent.${project.id}`, id); } catch { /* storage can be unavailable */ }
  };

  const load = useCallback(async () => {
    try {
      const g = await api.getGuard(project.id);
      if (isNativeDesktop()) {
        try {
          const source = await api.getGuardPassiveSource(project.id);
          setPassiveSourcePath(source.path ?? '');
          setGuard({
            ...g,
            passive_sarif_source_configured: source.enabled,
            passive_sarif_source_root_matches: source.root_matches,
            passive_sarif_source_error: source.error,
          });
        } catch {
          setGuard(g);
        }
      } else {
        setGuard(g);
      }
      setLoadFailed(false);
    } catch {
      setLoadFailed(true);
    }
  }, [project.id]);

  useEffect(() => { void load(); }, [load]);

  const say = (id: string, text: string | null) =>
    setNotice(n => {
      const next = { ...n };
      if (text) next[id] = text; else delete next[id];
      return next;
    });

  const fixWithAgent = async (f: GuardFinding) => {
    const agent = codingAgentById(agentId);
    if (!agent || !project.rootPath) return;
    say(f.id, null);
    setBusy(`fix:${f.id}`);
    // Queue the launch before switching workspaces so Build sees it on mount.
    setPendingTerminalLaunch({
      rootPath: project.rootPath,
      label: `${project.slug} · ${agent.command.split(' ')[0] || agent.label} · guard`,
      command: agent.command,
      followUpInput: guardFixDirective({
        projectName: project.name,
        projectRoot: project.rootPath,
        projectSlug: project.slug,
        finding: f,
      }),
    });
    const opened = navigateToTool('build');
    if (!opened) {
      say(f.id, 'Open the Build workspace to send this to a coding agent.');
      setBusy(null);
      return;
    }
    try {
      await api.markGuardFindingSent(project.id, f.id, agent.id);
    } catch (e) {
      say(f.id, `Sent to the agent, but the Guard could not record it: ${e instanceof Error ? e.message : String(e)}`);
    }
    await load();
    setBusy(null);
  };

  const verify = async (f: GuardFinding) => {
    setBusy(`verify:${f.id}`);
    say(f.id, null);
    try {
      const r = await api.verifyGuardFinding(project.id, f.id);
      setVerifyResult(v => ({ ...v, [f.id]: r }));
    } catch (e) {
      say(f.id, `Could not check this fix: ${e instanceof Error ? e.message : String(e)}`);
    }
    await load();
    setBusy(null);
  };

  const reasonTrim = reason.trim();
  const reasonError = reasonTrim.length === 0
    ? 'Give a reason (1–280 characters).'
    : reasonTrim.length > DISMISS_MAX
      ? `Reason is ${reasonTrim.length} characters; the limit is ${DISMISS_MAX}.`
      : null;

  const dismiss = async (f: GuardFinding) => {
    if (reasonError) return;
    setBusy(`dismiss:${f.id}`);
    say(f.id, null);
    try {
      await api.setGuardFindingStatus(project.id, f.id, { status: 'dismissed', reason: reasonTrim });
      setDismissing(null);
      setReason('');
    } catch (e) {
      say(f.id, `Could not dismiss: ${e instanceof Error ? e.message : String(e)}`);
    }
    await load();
    setBusy(null);
  };

  const reopen = async (f: GuardFinding) => {
    setBusy(`reopen:${f.id}`);
    say(f.id, null);
    try {
      await api.setGuardFindingStatus(project.id, f.id, { status: 'open' });
    } catch (e) {
      say(f.id, `Could not reopen: ${e instanceof Error ? e.message : String(e)}`);
    }
    await load();
    setBusy(null);
  };

  const rescan = async () => {
    setBusy('rescan');
    setRescanNote(null);
    try {
      const r = await api.requestGuardRescan(project.id);
      setRescanNote(r.queued
        ? 'Rescan queued. The Guard will scan this project shortly.'
        : `Rescan not started: ${r.reason || 'the Guard declined.'}`);
    } catch (e) {
      setRescanNote(`Rescan not started: ${e instanceof Error ? e.message : String(e)}`);
    }
    await load();
    setBusy(null);
  };

  const importSarif = async (file?: File) => {
    if (!file) return;
    setSarifImportNote(null);
    if (file.size > SARIF_MAX_BYTES) {
      setSarifImportNote('This report is over 512 KB. Choose a smaller SARIF file.');
      return;
    }
    setImportingSarif(true);
    try {
      const contents = await file.text();
      const result: GuardSarifImportResult = await api.importGuardSarif(project.id, contents);
      setSarifImportNote(importSummary(result));
      await load();
    } catch (error) {
      setSarifImportNote(`Import failed. Check that the daemon is online, then retry this file. ${error instanceof Error ? error.message : ''}`.trim());
    } finally {
      setImportingSarif(false);
    }
  };

  const savePassiveSource = async (path: string | null) => {
    setSavingPassiveSource(true);
    setPassiveSourceNote(null);
    try {
      const result = await api.configureGuardPassiveSource(project.id, path);
      setPassiveSourcePath(result.path ?? '');
      setGuard(current => current ? {
        ...current,
        passive_sarif_source_configured: result.enabled,
        passive_sarif_source_root_matches: result.root_matches ?? result.enabled,
        passive_sarif_source_error: result.error ?? null,
      } : current);
      const hasCounts = typeof result.imported === 'number'
        && typeof result.goals_created === 'number'
        && typeof result.failed === 'number';
      let note = 'Fixed report source removed.';
      if (result.enabled) {
        const firstCheck = hasCounts ? importSummary({
          imported: result.imported ?? 0,
          eligible: result.eligible ?? 0,
          goals_created: result.goals_created ?? 0,
          skipped: result.skipped ?? 0,
          failed: result.failed ?? 0,
          scanner_started: result.scanner_started ?? false,
        }) : 'Saved.';
        note = `${firstCheck} Future file changes are checked at startup and every five minutes.`;
      }
      setPassiveSourceNote(note);
      await load();
    } catch (error) {
      setPassiveSourceNote(`Could not save the fixed report source. ${error instanceof Error ? error.message : ''}`.trim());
    } finally {
      setSavingPassiveSource(false);
    }
  };

  // The panel's controls are the small size (20px, 11px label) — C4: was an
  // inline 4x8 padding and an 11px font on every Button and the select.
  const small: CSSProperties = { fontFamily: font.body };
  const severityColor = (s: string) =>
    s === 'high' || s === 'critical' ? colors.danger : s === 'medium' ? colors.warning : colors.textDim;

  if (!guard) {
    return (
      <Panel title="Security — from the Guard">
        <div style={{ fontSize: textSize.micro, color: colors.textDim, lineHeight: 1.5 }}>
          {loadFailed ? 'Could not read the Guard’s findings for this project.' : 'Reading the Guard’s findings…'}
        </div>
        {loadFailed && (
          <div style={{ marginTop: space.md }}>
            <Button colors={colors} size="small" onClick={() => void load()} style={small}>Try again</Button>
          </div>
        )}
      </Panel>
    );
  }

  const active = guard.findings.filter(f => !isClosed(f));
  const closed = guard.findings.filter(isClosed);
  const { counts } = guard;
  const shown = showAll ? active : active.slice(0, SHOWN);

  const rescanLabel = busy === 'rescan' ? 'Queuing…' : 'Rescan now';
  const rescanButton = (
    <Button colors={colors} size="small" onClick={() => void rescan()} disabled={busy === 'rescan' || !guard.enabled} style={small}
      title={guard.enabled ? 'Ask the Guard to scan this project now' : 'The Guard is off'}>
      {rescanLabel}
    </Button>
  );

  const summary = [
    `${counts.active} active`,
    counts.open > 0 ? `${counts.open} open` : null,
    counts.sent > 0 ? `${counts.sent} sent to an agent` : null,
    counts.awaiting_rescan > 0 ? `${counts.awaiting_rescan} awaiting rescan` : null,
    counts.unconfirmed > 0 ? `${counts.unconfirmed} unconfirmed` : null,
    `${counts.fixed} fixed`,
    `${counts.dismissed} dismissed`,
  ].filter(Boolean).join(' · ');

  let emptyText: string | null = null;
  if (active.length === 0) {
    const attemptFailed = Boolean(
      guard.last_attempt && (!guard.last_scan || guard.last_attempt > guard.last_scan),
    );
    emptyText = attemptFailed
      ? `Last sweep did not finish (${formatDate(guard.last_attempt)})${guard.last_scan ? ` — previous clean scan ${formatDate(guard.last_scan)}` : ' — not a clean scan.'}`
      : guard.last_scan
        ? `Scanned ${formatDate(guard.last_scan)} — no open findings.${guard.enabled ? '' : ' The Guard is currently off.'}`
        : !guard.enabled
          ? 'The Guard is off — enable security sweeps in Settings → Agents to scan this project.'
          : 'Never scanned — waiting on the Guard’s first sweep of this project.';
  }

  const chipColor = (f: GuardFinding): string => {
    switch (statusOf(f)) {
      case 'reopened': return colors.danger;
      case 'fix_committed': return colors.success;
      case 'not_seen': return colors.warning;
      case 'fixed': return colors.success;
      case 'sent': return colors.cyan;
      default: return colors.textMuted;
    }
  };

  const renderFinding = (f: GuardFinding) => {
    const closedItem = isClosed(f);
    const res = verifyResult[f.id];
    const st = statusOf(f);
    return (
      <div key={f.id} data-testid="guard-finding" style={{ display: 'flex', gap: space.lg, alignItems: 'baseline' }}>
        <span style={{
          fontSize: textSize.micro, fontWeight: 700, flexShrink: 0,
          color: severityColor(f.severity),
          lineHeight: '18px', width: 64,
        }}>
          {SEVERITY_LABEL[f.severity] ?? f.severity}
        </span>
        <div style={{ minWidth: 0, flex: 1 }}>
          <div style={{ fontSize: textSize.caption, color: colors.text, lineHeight: 1.5, ...clampLines(2) }}>
            {plainText(f.title)}
          </div>
          <div style={{ fontSize: textSize.caption1, color: colors.textMuted, marginTop: space.xxs, display: 'flex', gap: space.md, flexWrap: 'wrap', alignItems: 'center' }}>
            <span data-testid="guard-chip" style={{
              fontWeight: 600, color: chipColor(f), border: `1px solid ${colors.border}`,
              borderRadius: radius.xs, padding: `0 ${space.sm}px`,
            }}>{statusLabel(f, agentName)}</span>
            {f.cwe && <span>{f.cwe}</span>}
            {f.location && <span style={{ fontFamily: font.mono }}>{f.location}</span>}
            <span>{formatDate(f.found_at)}</span>
          </div>
          {f.remediation && plainText(f.remediation) !== plainText(f.title) && !closedItem && (
            <div style={{ fontSize: textSize.micro, color: colors.textMuted, marginTop: space.xxs, lineHeight: 1.5, ...clampLines(3) }}>
              {plainText(f.remediation)}
            </div>
          )}
          {st === 'fixed' && f.fix_commit && (
            <div style={{ fontSize: textSize.micro, color: colors.textMuted, marginTop: space.xxs }}>
              Fixed in <span style={{ fontFamily: font.mono }}>{f.fix_commit.slice(0, 7)}</span>
              {f.fix_commit_subject ? ` — ${f.fix_commit_subject}` : ''}
            </div>
          )}
          {st === 'fix_committed' && f.fix_commit && (
            <div style={{ fontSize: textSize.micro, color: colors.textMuted, marginTop: space.xxs }}>
              Commit <span style={{ fontFamily: font.mono }}>{f.fix_commit.slice(0, 7)}</span>
              {f.fix_commit_subject ? ` — ${f.fix_commit_subject}` : ''}. The next scan will confirm it.
            </div>
          )}
          {st === 'dismissed' && f.dismissed_reason && (
            <div style={{ fontSize: textSize.micro, color: colors.textMuted, marginTop: space.xxs }}>
              Reason: {f.dismissed_reason}
            </div>
          )}
          {res && (
            <div data-testid="guard-verify" style={{ fontSize: textSize.micro, color: colors.textMuted, marginTop: space.xs, lineHeight: 1.5 }}>
              <div style={{ color: res.verified ? colors.success : colors.text }}>
                {res.verified ? 'Fix found.' : 'No fix found yet.'} {res.detail}
              </div>
              {res.checks.map(c => (
                <div key={c.id}>{c.passed ? 'Yes' : 'No'} — {c.label}: {c.detail}</div>
              ))}
              {res.verified && res.rescan_requested && <div>A rescan was requested to confirm it.</div>}
            </div>
          )}
          {notice[f.id] && (
            <div role="status" style={{ fontSize: textSize.micro, color: colors.warning, marginTop: space.xs }}>{notice[f.id]}</div>
          )}
          <div style={{ display: 'flex', gap: space.sm, marginTop: space.sm, flexWrap: 'wrap' }}>
            {!closedItem && (
              <>
                {f.status !== 'fix_committed' && (
                <Button colors={colors} size="small" style={small}
                  disabled={!project.rootPath || busy === `fix:${f.id}`}
                  title={project.rootPath
                    ? `Open ${codingAgentById(agentId)?.label ?? 'the agent'} in Build with this finding`
                    : 'Add a root path to this project to launch a coding agent here.'}
                  onClick={() => void fixWithAgent(f)}>
                  Fix with agent
                </Button>
                )}
                <Button colors={colors} size="small" style={small} disabled={busy === `verify:${f.id}`}
                  onClick={() => void verify(f)}>
                  {busy === `verify:${f.id}` ? 'Checking…' : 'Verify fix'}
                </Button>
                <Button colors={colors} size="small" style={small} onClick={() => { setDismissing(f.id); setReason(''); }}>
                  Dismiss
                </Button>
              </>
            )}
            {closedItem && (
              <Button colors={colors} size="small" style={small} disabled={busy === `reopen:${f.id}`} onClick={() => void reopen(f)}>
                Reopen
              </Button>
            )}
          </div>
          {dismissing === f.id && (
            <div style={{ marginTop: space.sm, display: 'flex', flexDirection: 'column', gap: space.xs }}>
              <TextField
                size="small"
                aria-label="Reason for dismissing"
                value={reason}
                onChange={e => setReason(e.target.value)}
                placeholder="Why is this not a problem? (1–280 characters)"
                invalid={reason.length > 0 && Boolean(reasonError)}
                style={{ fontFamily: font.body }}
              />
              {reason.length > 0 && reasonError && (
                <div role="alert" style={{ fontSize: textSize.micro, color: colors.warning }}>{reasonError}</div>
              )}
              <div style={{ display: 'flex', gap: space.sm }}>
                <Button colors={colors} size="small" style={small} disabled={Boolean(reasonError) || busy === `dismiss:${f.id}`}
                  onClick={() => void dismiss(f)}>
                  Confirm dismiss
                </Button>
                <Button colors={colors} size="small" style={small} onClick={() => { setDismissing(null); setReason(''); }}>
                  Cancel
                </Button>
              </div>
            </div>
          )}
        </div>
      </div>
    );
  };

  const dependencyCheck = guard.service?.dependency_preflight;
  const dependencyStatus = (
    <div style={{ fontSize: textSize.micro, color: colors.textMuted, lineHeight: 1.5 }}>
      {dependencyCheck ? <div role="status">
        {dependencyCheck.dependencies_ready ? 'Dependencies ready' : 'Dependencies unavailable'} on {dependencyCheck.target}
        {' · checked '}{new Date(dependencyCheck.checked_at).toLocaleString()}.
        {dependencyCheck.error ? ` ${dependencyCheck.error}` : ''}
        {' This checks Docker and the scanner; it does not run a scan.'}
      </div> : <div>Dependencies have not been checked since the daemon started.</div>}
      <Button colors={colors} size="small" style={small} disabled={probing} onClick={() => void probeDependencies()}>
        {probing ? 'Checking dependencies…' : 'Check dependencies'}
      </Button>
      {probeError && <div role="alert">{probeError}</div>}
    </div>
  );

  const sarifImport = isNativeDesktop() ? (
    <div style={{ display: 'flex', flexDirection: 'column', gap: space.xs, padding: `${space.sm}px 0` }}>
      <div style={{ display: 'flex', gap: space.md, alignItems: 'center', flexWrap: 'wrap' }}>
        <label htmlFor={`guard-sarif-${project.id}`} style={{ fontSize: textSize.micro, color: colors.textDim }}>
          Local advisory report · owner desktop only
        </label>
        <Button colors={colors} size="small" style={small} disabled={importingSarif} onClick={() => {
          document.getElementById(`guard-sarif-${project.id}`)?.click();
        }}>
          {importingSarif ? 'Importing…' : 'Import SARIF'}
        </Button>
        <FilePickerInput
          id={`guard-sarif-${project.id}`}
          aria-label="Choose local SARIF report"
          accept=".sarif,.json,application/sarif+json,application/json"
          hidden
          disabled={importingSarif}
          onChange={event => {
            const selected = event.currentTarget.files?.[0];
            event.currentTarget.value = '';
            void importSarif(selected);
          }}
        />
        <span style={{ fontSize: textSize.micro, color: colors.textMuted }}>
          Passive import; no scanner runs. Reports are treated as untrusted data.
        </span>
      </div>
      {dependencyCheck && !dependencyCheck.dependencies_ready && <div style={{ fontSize: textSize.micro, color: colors.warning }}>
        The scanner is unavailable; local report import remains available.
      </div>}
      <div style={{ display: 'flex', alignItems: 'center', gap: space.sm, flexWrap: 'wrap' }}>
        <TextField
          size="small"
          aria-label="Fixed local SARIF path"
          value={passiveSourcePath}
          onChange={event => setPassiveSourcePath(event.target.value)}
          placeholder="reports/guard.sarif"
          disabled={savingPassiveSource}
          style={{ fontFamily: font.mono, width: 230 }}
        />
        <Button colors={colors} size="small" style={small}
          disabled={savingPassiveSource || !passiveSourcePath.trim()}
          onClick={() => void savePassiveSource(passiveSourcePath.trim())}>
          {savingPassiveSource ? 'Saving…' : 'Watch this file'}
        </Button>
        {guard.passive_sarif_source_configured && <Button colors={colors} size="small" style={small}
          disabled={savingPassiveSource} onClick={() => void savePassiveSource(null)}>
          Remove watched file
        </Button>}
        <span style={{ fontSize: textSize.micro, color: colors.textMuted }}>
          Optional project-relative SARIF path; owner desktop only.
        </span>
      </div>
      {guard.passive_sarif_source_configured && !passiveSourceNote && <div style={{ fontSize: textSize.micro, color: colors.textMuted }}>
        A fixed report source is active. Enter another relative path to replace it, or remove it below.
      </div>}
      {guard.passive_sarif_source_configured && guard.passive_sarif_source_root_matches === false && <div role="alert" style={{ fontSize: textSize.micro, color: colors.warning }}>
        This project’s local root changed. The report is paused until the owner reconfigures or removes it.
      </div>}
      {guard.passive_sarif_source_configured && guard.passive_sarif_source_root_matches !== false && guard.passive_sarif_source_error && <div role="alert" data-testid="guard-passive-source-error" style={{ fontSize: textSize.micro, color: colors.warning }}>
        {passiveSourceErrorText(guard.passive_sarif_source_error)}
      </div>}
      {passiveSourceNote && <div role="status" data-testid="guard-passive-source-note" style={{ fontSize: textSize.micro, color: colors.textMuted }}>
        {passiveSourceNote}
      </div>}
      {sarifImportNote && <div role="status" data-testid="guard-sarif-import-note" style={{ fontSize: textSize.micro, color: colors.textMuted, lineHeight: 1.5 }}>
        {sarifImportNote}
      </div>}
    </div>
  ) : (
    <div style={{ fontSize: textSize.micro, color: colors.textMuted }}>
      Local SARIF import is available from the owner desktop app.
    </div>
  );

  const fullPanel = (
    <Panel title="Security — from the Guard" action={rescanButton}>
      {dependencyStatus}
      {sarifImport}
      <div style={{ display: 'flex', flexDirection: 'column', gap: space.xl }}>
        <div data-testid="guard-summary" style={{ fontSize: textSize.micro, color: colors.textDim, lineHeight: 1.5 }}>
          {summary}
        </div>
        {rescanNote && (
          <div role="status" data-testid="guard-rescan-note" style={{ fontSize: textSize.micro, color: colors.textMuted }}>
            {rescanNote}
          </div>
        )}
        {!guard.enabled && active.length > 0 && (
          <div style={{ fontSize: textSize.micro, color: colors.textDim }}>
            The Guard is currently off. These are from earlier scans.
          </div>
        )}
        {emptyText && (
          <div style={{ fontSize: textSize.micro, color: colors.textDim, lineHeight: 1.5 }}>{emptyText}</div>
        )}
        {active.length > 0 && (
          <div style={{ display: 'flex', alignItems: 'center', gap: space.md }}>
            <span style={{ fontSize: textSize.micro, color: colors.textDim }}>Send to</span>
            <Select
              size="small"
              aria-label="Coding agent"
              value={agentId}
              onChange={e => setAgentId(e.target.value)}
              style={{ ...small, opacity: project.rootPath ? 1 : 0.5 }}
            >
              {CODING_AGENTS.map(a => (
                <option key={a.id} value={a.id} title={a.tooltip}>{codingAgentSelectLabel(a)}</option>
              ))}
            </Select>
          </div>
        )}
        {shown.map(renderFinding)}
        {active.length > SHOWN && (
          <Button colors={colors} size="small" style={small} onClick={() => setShowAll(v => !v)}>
            {showAll ? 'Show fewer' : `Show ${active.length - SHOWN} more`}
          </Button>
        )}
        {closed.length > 0 && (
          <div>
            <Button colors={colors} size="small" style={small} aria-expanded={showClosed} onClick={() => setShowClosed(v => !v)}>
              {showClosed ? 'Hide' : 'Show'} closed ({counts.fixed} fixed, {counts.dismissed} dismissed)
            </Button>
            <Expand open={showClosed}>
<div data-testid="guard-closed" style={{ display: 'flex', flexDirection: 'column', gap: space.xl, marginTop: space.lg }}>
                {closed.map(renderFinding)}
              </div>
</Expand>
          </div>
        )}
      </div>
    </Panel>
  );
  if (!compact) return fullPanel;
  const urgent = active.filter(f => f.severity === 'high' || f.severity === 'critical').length;
  const severityRank = (f: GuardFinding) => {
    const rank = ['critical', 'high', 'medium', 'low'].indexOf(f.severity);
    return rank < 0 ? 4 : rank;
  };
  const preview = [...active].sort((a, b) => severityRank(a) - severityRank(b)).slice(0, 2);
  return (
    <>
      <Panel title="Security" action={<Button size="legacy" colors={colors} variant="bare" onClick={() => setExpanded(true)}>Review security</Button>}>
        <div style={{ fontSize: textSize.caption, color: urgent ? colors.danger : colors.textMuted }}>
          {counts.active} active findings{urgent > 0 ? ` · ${urgent} high or critical` : ''}
        </div>
        {dependencyStatus}
        {emptyText && <p style={{ fontSize: textSize.micro, color: colors.textDim, lineHeight: 1.5 }}>{emptyText}</p>}
        {!guard.enabled && active.length > 0 && <p style={{ fontSize: textSize.micro, color: colors.textDim }}>The Guard is off. These findings are from earlier scans.</p>}
        {preview.map(f => <div key={f.id} style={{ marginTop: space.md, fontSize: textSize.caption, ...clampLines(2) }}>
          <span style={{ color: severityColor(f.severity) }}>{f.severity} · </span>{plainText(f.title)}
        </div>)}
        {active.length > 0 && <div style={{ marginTop: space.md, fontSize: textSize.micro, color: colors.textDim }}>
          {guard.last_scan ? `Last scan ${formatDate(guard.last_scan)}` : 'No completed scan recorded'}
          {guard.last_attempt && (!guard.last_scan || guard.last_attempt > guard.last_scan) ? ' · Latest sweep did not finish' : ''}
        </div>}
      </Panel>
      {expanded && <DetailModal title="Project security" width={820} onClose={() => setExpanded(false)}>{fullPanel}</DetailModal>}
    </>
  );
}

function importSummary(result: GuardSarifImportResult): string {
  const parts = [`Imported ${result.imported} new finding${result.imported === 1 ? '' : 's'}`];
  if (result.eligible) parts.push(`${result.eligible} eligible for local repair`);
  if (result.goals_created) parts.push(`${result.goals_created} repair${result.goals_created === 1 ? '' : 's'} queued`);
  if (result.skipped) parts.push(`${result.skipped} skipped by Guard settings or limits`);
  if (result.failed) parts.push(`${result.failed} could not be queued; retry by importing this file again`);
  parts.push(result.scanner_started ? 'A scan was started' : 'No scanner was run');
  return `${parts.join(' · ')}.`;
}
