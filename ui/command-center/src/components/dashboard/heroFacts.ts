/**
 * The Home hero's facts, pure (live containers, 2026-11-24).
 *
 * The hero follows ONE task and says what changed, why it matters and what the
 * choices do, from rows the hub really serves. It never invents: a recommendation
 * is named only where the data carries one (a choice's `default`), progress
 * is shown only where a real value exists (none of the dashboard's today:
 * `progress` there is elapsed-time arithmetic), and a task that leaves the
 * running list is "no longer active", not "done".
 */
import type { InFlightSession } from './useDashboard';
import type { DashboardInsights, DigestItem } from './cards/useDashboardInsights';
import type { Decision, DispatchEvidenceData, EvidenceDigestData } from './decisions/types';
import { checkApprovalOf, choiceOptions, recommendedChoiceId } from './decisions/types';
import { decisionPlan, toolArgumentsText } from './decisions/decisionEffects';
import { humanToolName, kindLabel, plainCause } from './decisions/decisionEvidence';

export interface HeroEvidence {
  digest: EvidenceDigestData | null;
  dispatch: DispatchEvidenceData | null;
}

/** The one open decision the hero leads with: the daemon's own top pick if it picked a decision, else the first open. */
export function pickLeadDecision(decisions: readonly Decision[] | undefined, insights: DashboardInsights | null): Decision | null {
  const open = (decisions ?? []).filter(d => d.status === 'open');
  if (open.length === 0) return null;
  const top = insights?.todayFocus.top;
  if (top && top.kind === 'decision') {
    const hit = open.find(d => d.id === top.refId);
    if (hit) return hit;
  }
  return open[0];
}

const text = (v: unknown): string | null => (typeof v === 'string' && v.trim() ? v.trim() : null);
const obj = (v: unknown): Record<string, unknown> | null => (v && typeof v === 'object' && !Array.isArray(v) ? v as Record<string, unknown> : null);

/** What the request would touch, as plain lines. Whole text, never cut. */
export function decisionScope(d: Decision): string[] {
  const payload = obj(d.payload);
  const lines: string[] = [];
  const tool = text(payload?.tool_name);
  if (tool) lines.push(`Tool: ${humanToolName(tool)}`);
  const what = text(payload?.description);
  if (what) lines.push(what);
  const check = checkApprovalOf(d);
  if (check?.command) lines.push(`Command: ${check.command}`);
  // A permission request: the command it would run (`payload.arguments`, or a
  // session gate's `input`) and the hub's security note, whole.
  const args = toolArgumentsText(d);
  if (args) lines.push(`Arguments:\n${args}`);
  const security = text(payload?.security_message);
  if (security) lines.push(`Security note: ${security}`);
  const input = args ? null : obj(payload?.input);
  if (input) {
    for (const key of ['command', 'path', 'file_path', 'url', 'query']) {
      const v = text(input[key]);
      if (v) lines.push(`${key.replace('_', ' ')}: ${v}`);
    }
  }
  return lines;
}

export interface DecisionBrief {
  id: string;
  kind: string;
  headline: string;
  /** Why it is here, in the daemon's words or the local classifier's. Whole. */
  cause: string;
  scope: string[];
  /** What each choice does, one sentence each. */
  consequences: Array<{ label: string; effect: string; primary: boolean }>;
  /** Only when the data carries a recommendation. */
  recommended: string | null;
  ageIso: string;
  goalId: string | null;
  projectId: string | null;
}

export function decisionBrief(d: Decision, agentName: string): DecisionBrief {
  const plan = decisionPlan(d, agentName);
  const consequences = plan.actions
    .filter(a => a.role !== 'danger')
    .map(a => ({ label: a.label.replace(/…$/, ''), effect: a.effect, primary: a.role === 'primary' }));
  let recommended: string | null = null;
  const rec = recommendedChoiceId(d);
  if (rec) recommended = choiceOptions(d).find(o => o.id === rec)?.label ?? null;
  return {
    id: d.id, kind: kindLabel(d), headline: d.headline.trim(), cause: plainCause(d, agentName),
    scope: decisionScope(d), consequences, recommended, ageIso: d.created_at,
    goalId: d.goal_id, projectId: d.project_id,
  };
}

/** The verified result, from the evidence the hub holds for the decision's goal. Empty when it holds none. */
export function evidenceLines(e: HeroEvidence | null): string[] {
  if (!e) return [];
  const out: string[] = [];
  const d = e.digest;
  if (d) {
    if (d.checks_summary?.one_line) out.push(d.checks_summary.one_line);
    if (d.verifier_summary) out.push(d.verifier_summary);
    if (d.independent_review?.one_line) out.push(d.independent_review.one_line);
    const files = d.diff?.files_changed;
    if (typeof files === 'number' && files > 0) {
      out.push(`${files} ${files === 1 ? 'file' : 'files'} changed (+${d.diff.insertions} / -${d.diff.deletions})`);
    }
  } else if (e.dispatch && e.dispatch.files_changed > 0) {
    out.push(`${e.dispatch.files_changed} ${e.dispatch.files_changed === 1 ? 'file' : 'files'} changed (+${e.dispatch.insertions} / -${e.dispatch.deletions})`);
  }
  return out;
}

/** The worker's own closing words, when the hub kept them. */
export function workerSummary(e: HeroEvidence | null): string | null {
  return text(e?.dispatch?.worker_summary);
}

export type HeroLead =
  | { kind: 'decision'; brief: DecisionBrief }
  | { kind: 'working'; sessions: InFlightSession[] }
  | { kind: 'stopped'; id: string; title: string }
  | { kind: 'finished'; items: DigestItem[] }
  | { kind: 'stalled'; items: DigestItem[] }
  | { kind: 'memories'; count: number };

export interface LeadInput {
  decision: Decision | null;
  agentName: string;
  inFlight: readonly InFlightSession[];
  stopped: { id: string; title: string } | null;
  insights: DashboardInsights | null;
}

export function leadOf(i: LeadInput): HeroLead | null {
  if (i.decision) return { kind: 'decision', brief: decisionBrief(i.decision, i.agentName) };
  if (i.inFlight.length > 0) return { kind: 'working', sessions: [...i.inFlight] };
  if (i.stopped) return { kind: 'stopped', ...i.stopped };
  const digest = i.insights?.overnightDigest;
  if (digest && digest.finished.length > 0) return { kind: 'finished', items: digest.finished };
  if (digest && digest.stalledNew.length > 0) return { kind: 'stalled', items: digest.stalledNew };
  if (digest && digest.newMemories > 0) return { kind: 'memories', count: digest.newMemories };
  return null;
}

/** ONE compact count line: "1 needs you · 2 running · 3 finished lately". Null when nothing is known. */
export function countSummary(n: { needYou: number | null; running: number; finished: number | null; attention?: number | null }): string | null {
  const parts: string[] = [];
  if (n.needYou !== null && n.needYou > 0) parts.push(`${n.needYou} ${n.needYou === 1 ? 'needs' : 'need'} you`);
  if (n.attention != null && n.attention > 0) parts.push(`${n.attention} ${n.attention === 1 ? 'goal needs' : 'goals need'} attention`);
  if (n.running > 0) parts.push(`${n.running} running`);
  if (n.finished !== null && n.finished > 0) parts.push(`${n.finished} finished lately`);
  if (parts.length > 0) return parts.join(' · ');
  if (n.needYou === 0 && (n.attention === 0 || n.attention === undefined)) return 'Nothing needs you right now';
  return null;
}
