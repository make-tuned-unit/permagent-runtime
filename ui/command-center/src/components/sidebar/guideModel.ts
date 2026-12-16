import type { RosterResponse } from '../../lib/agentsApi';
import type { DashboardInsights } from '../dashboard/cards/useDashboardInsights';
import type { QuickAction } from './actionCatalog';

export interface GuideData {
  home: Pick<DashboardInsights, 'fleetKpis'>;
  roster: Pick<RosterResponse, 'workers' | 'capabilities'>;
  learning: { learn_next: { id: string }[] };
}
export type Snapshot = { [K in keyof GuideData]?: GuideData[K] | null };
export interface LocalContext {
  waiting: boolean;
  voiceFailed: boolean;
  route?: string;
}

const lessonActions = new Map([
  ['scheduler', 'automate.create'], ['run_roster', 'automate.activity'],
  ['voice', 'chat'], ['meeting_dictation', 'record'], ['projects', 'projects.kanban'],
  ['decision_inbox', 'decisions'], ['brain', 'brain'], ['devices', 'settings.devices'],
  ['web_search', 'settings.services'], ['persona', 'settings.agent'], ['downloads_inbox', 'settings.inbox'],
  ['finance_tab', 'finance.household'], ['cost_optimizer', 'settings.spend'],
]);

/** Only local action IDs are executable. An endpoint can supply facts, never instructions. */
export function nextStep(actions: QuickAction[], data: Snapshot, local: LocalContext) {
  const offer = (id: string, reason: string) => {
    const action = actions.find(item => item.id === id);
    return action && { action, reason };
  };
  if (local.waiting) return offer('chat', 'A tool is waiting for your approval in this conversation.');
  if (local.voiceFailed) return offer('chat', 'Voice needs attention. Check the message by the mic or continue typing.');
  if (local.route === 'disabled' || local.route === 'half_configured')
    return offer('settings.models', 'The chat model is off or its setup is incomplete.');
  const count = data.home?.fleetKpis?.pendingDecisionCount;
  if (count && Number.isSafeInteger(count) && count > 0) {
    const inbox = offer('decisions', count === 1 ? 'One decision is waiting in your inbox.' : `${count} decisions are waiting in your inbox.`);
    if (inbox) return inbox;
  }
  const failed = data.roster?.workers.filter(worker => worker?.health_state === 'failing').length;
  if (failed) return offer('settings.agents', failed === 1 ? 'One background agent is reporting failures.' : `${failed} background agents are reporting failures.`);
  const stalled = data.home?.fleetKpis?.stalledGoalCount;
  if (stalled && Number.isSafeInteger(stalled) && stalled > 0) {
    const goal = offer('dashboard.today_focus', stalled === 1 ? 'One goal is stalled.' : `${stalled} goals are stalled.`);
    if (goal) return goal;
  }
  for (const feature of data.learning?.learn_next ?? []) {
    const id = lessonActions.get(feature?.id);
    if (!id) continue;
    const next = offer(id, 'No recent activity for this feature.');
    if (next) return next;
  }
  return offer('settings.agents', 'See which agents are available and check their recent work.');
}

export function workerStatus(data: Snapshot, id: 'initiative' | 'playbook') {
  const worker = data.roster?.workers.find(item => item?.id === id);
  if (worker?.health_state === 'paused') return 'Paused';
  if (worker?.gate?.config_key !== id + '_enabled' || typeof worker.gate.enabled !== 'boolean') return 'Status unknown';
  if (!worker.gate.enabled) return 'Off';
  switch (worker.health_state) {
    case 'failing': return 'On · failing';
    case 'late': return 'On · late';
    case 'disabled': return 'Unavailable';
    case 'never_run': return 'On · no runs yet';
    default: return 'On';
  }
}
