import { describe, expect, it } from 'vitest';
import type { Decision } from './decisions/types';
import type { DashboardInsights } from './cards/useDashboardInsights';
import { countSummary, decisionScope, evidenceLines, leadOf, pickLeadDecision, workerSummary } from './heroFacts';

const dec = (id: string, over: Partial<Decision> = {}): Decision => ({
  id, kind: 'risk_gate', goal_id: null, project_id: null, tier: 2, headline: `H ${id}`, detail: '', payload: {},
  rank: 1, status: 'open', answer: null, answer_note: null, answer_choice_id: null, answer_input: null, acted_by: null,
  created_at: '2026-11-24T08:00:00Z', resolved_at: null, ...over,
});
const ins = (top: DashboardInsights['todayFocus']['top'], over: Partial<DashboardInsights['overnightDigest']> = {}): DashboardInsights => ({
  todayFocus: { top, runnersUp: [] },
  overnightDigest: { finished: [], stalledNew: [], newDecisions: [], newMemories: 0, quiet: true, ...over },
  fleetKpis: { projectCount: 1, activeGoalCount: 1, stalledGoalCount: 0, pendingDecisionCount: 0, sessionsToday: 0 },
  stalledPatterns: [], projectHealthGrid: [], watcherInsight: { isToday: false, latest: null },
});

describe('pickLeadDecision', () => {
  it('prefers the daemon\'s own top decision, else the first open one, and ignores answered rows', () => {
    const list = [dec('a'), dec('b'), dec('c', { status: 'answered' })];
    expect(pickLeadDecision(list, ins({ kind: 'decision', refId: 'b', projectId: null, title: 't', reason: 'r' }))!.id).toBe('b');
    expect(pickLeadDecision(list, ins({ kind: 'goal', refId: 'b', projectId: null, title: 't', reason: 'r' }))!.id).toBe('a');
    expect(pickLeadDecision([dec('c', { status: 'answered' })], null)).toBeNull();
    expect(pickLeadDecision(undefined, null)).toBeNull();
  });
});

describe('decisionScope', () => {
  it('names the tool and the whole command, uncut', () => {
    const long = 'x'.repeat(900);
    const lines = decisionScope(dec('a', { kind: 'tool_approval', payload: { tool_name: 'developer__shell', input: { command: long } } }));
    expect(lines[0]).toBe('Tool: shell');
    expect(lines.join('\n')).toContain(long);
  });
  it('shows a tool approval\'s arguments (payload.arguments) and security note, whole', () => {
    const long = 'y'.repeat(900);
    const lines = decisionScope(dec('a', { kind: 'tool_approval', payload: { tool_name: 'developer__shell', arguments: { command: long }, security_message: 'Possible prompt injection: ' + long } }));
    const all = lines.join('\n');
    expect(all).toContain(long);
    expect(all).toContain('Security note: Possible prompt injection');
    expect(all.split(long).length - 1).toBe(2);
  });
  it('is empty when the payload says nothing', () => {
    expect(decisionScope(dec('a'))).toEqual([]);
  });
});

describe('evidence', () => {
  it('reads only what the hub holds, and nothing when it holds nothing', () => {
    expect(evidenceLines(null)).toEqual([]);
    expect(evidenceLines({ digest: null, dispatch: null })).toEqual([]);
    expect(workerSummary({ digest: null, dispatch: null })).toBeNull();
  });
  it('falls back to the dispatch diffstat when there is no digest', () => {
    const lines = evidenceLines({ digest: null, dispatch: { files_changed: 1, insertions: 2, deletions: 3, commits: [], diffstat: '', worktree_path: '', baseline_commit: '', worker_summary: ' done ' } });
    expect(lines).toEqual(['1 file changed (+2 / -3)']);
    expect(workerSummary({ digest: null, dispatch: { worker_summary: ' done ' } as never })).toBe('done');
  });
});

describe('leadOf', () => {
  const base = { agentName: 'Aria', inFlight: [], stopped: null, insights: null, decision: null };
  it('a decision outranks running work, which outranks a stopped note, which outranks the digest', () => {
    const running = [{ id: 's', title: 'T', started_at: '', state: 'thinking', progress: 0.5 }];
    expect(leadOf({ ...base, decision: dec('a'), inFlight: running })!.kind).toBe('decision');
    expect(leadOf({ ...base, inFlight: running, stopped: { id: 'x', title: 'X' } })!.kind).toBe('working');
    expect(leadOf({ ...base, stopped: { id: 'x', title: 'X' }, insights: ins(null, { finished: [{ id: 'f', title: 'F', projectId: null }] }) })!.kind).toBe('stopped');
    expect(leadOf({ ...base, insights: ins(null, { finished: [{ id: 'f', title: 'F', projectId: null }] }) })!.kind).toBe('finished');
    expect(leadOf(base)).toBeNull();
  });
});

describe('countSummary', () => {
  it('is one compact line, and says nothing when nothing is known', () => {
    expect(countSummary({ needYou: 1, running: 2, finished: 3 })).toBe('1 needs you · 2 running · 3 finished lately');
    expect(countSummary({ needYou: 3, running: 0, finished: 0 })).toBe('3 need you');
    expect(countSummary({ needYou: 0, running: 0, finished: null })).toBe('Nothing needs you right now');
    expect(countSummary({ needYou: null, running: 0, finished: null })).toBeNull();
  });
});
