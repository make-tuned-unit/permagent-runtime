import { useEffect, useRef, useState } from 'react';
import { FiBookOpen, FiCheckCircle, FiClock, FiEdit3, FiFileText, FiGrid, FiHeadphones, FiLayers, FiMic, FiMonitor, FiRefreshCw, FiSettings, FiShield, FiUsers, FiZap } from 'react-icons/fi';
import type { IconType } from 'react-icons';
import { apiFetchOptional, isNativeDesktop } from '../../lib/api';
import { useCommandCenter } from '../../lib/store';
import { radius, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import type { QuickAction } from './actionCatalog';
import { nextStep, workerStatus, type GuideData, type Snapshot } from './guideModel';

const sections = ['Start', 'Voice', 'Work', 'Computer', 'Memory', 'Setup'] as const;
type Section = typeof sections[number];

const sources = {
  home: '/api/dashboard/insights',
  roster: '/api/agents/roster',
  learning: '/api/onboarding/status',
};

// Fetch only while the guide is open. Bound even a transport that ignores abort.
// Preserve successful sources when another is offline or from an older daemon.
function useSnapshot() {
  const [version, setVersion] = useState(0);
  const [data, setData] = useState<Snapshot>({});
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    const timer = setTimeout(() => {
      controller.abort();
      setData(current => ({ home: null, roster: null, learning: null, ...current }));
    }, 6000);
    async function load<K extends keyof GuideData>(key: K) {
      try {
        const value = await apiFetchOptional<GuideData[K]>(sources[key], { signal });
        if (signal.aborted) return;
        const valid = key === 'home' ? typeof (value as GuideData['home'])?.fleetKpis?.pendingDecisionCount === 'number'
          : key === 'learning' ? Array.isArray((value as GuideData['learning'])?.learn_next)
          : Array.isArray((value as GuideData['roster'])?.workers);
        setData(current => ({ ...current, [key]: valid ? value : null }));
      } catch {
        if (!signal.aborted) setData(current => ({ ...current, [key]: null }));
      }
    }
    void Promise.all([load('home'), load('roster'), load('learning')]).then(() => clearTimeout(timer));
    return () => { clearTimeout(timer); controller.abort(); };
  }, [version]);
  const loading = Object.keys(data).length < 3;
  return { data, loading, refresh() { setData({}); setVersion(v => v + 1); } };
}

interface Prerequisites {
  supported: boolean;
  flag_enabled: boolean;
  accessibility_granted: boolean | null;
}

function ComputerCheck({ extension }: { extension?: boolean }) {
  const { colors } = useTheme();
  const [check, setCheck] = useState<Prerequisites | 'unknown' | 'loading' | null>(null);
  const current = useRef<AbortController | null>(null);
  useEffect(() => () => current.current?.abort(), []);
  function inspect() {
    current.current?.abort();
    const controller = new AbortController();
    current.current = controller;
    setCheck('loading');
    const timer = setTimeout(() => {
      if (controller.signal.aborted) return;
      controller.abort();
      setCheck('unknown');
    }, 6000);
    void apiFetchOptional<Prerequisites>('/api/desktop/readiness', { signal: controller.signal })
      .then(result => {
        if (!controller.signal.aborted) setCheck(typeof result?.supported === 'boolean' &&
          typeof result.flag_enabled === 'boolean' &&
          (typeof result.accessibility_granted === 'boolean' || result.accessibility_granted === null)
          ? result : 'unknown');
      }, () => { if (!controller.signal.aborted) setCheck('unknown'); })
      .finally(() => clearTimeout(timer));
  }
  const native = isNativeDesktop();
  return <div style={{ background: colors.fillSubtle, borderRadius: radius.md, padding: space.lg }}>
    <strong>Desktop Control</strong>
    <div style={{ color: colors.textMuted, marginBlock: space.sm }}>
      {native ? 'Check this Mac without listing apps, reading windows or changing permissions.'
        : 'Open this guide in the desktop app to check macOS Accessibility and control settings.'}
    </div>
    {native && <Button type="button" colors={colors} disabled={check === 'loading'} onClick={inspect}>
      {check === 'loading' ? 'Checking…' : check ? 'Check again' : 'Check this Mac'}
    </Button>}
    <div role="status" style={{ marginTop: space.sm }}>
      {check === 'unknown' ? 'Couldn’t verify this Mac. Check the local connection and app version.'
        : check && typeof check === 'object' && (!check.supported ? 'Desktop Control requires macOS.' : <>
          <div>Desktop extension · {extension === true ? 'Enabled' : extension === false ? 'Off' : 'Unverified'}</div>
          <div>Control switch · {check.flag_enabled ? 'On' : 'Off'}</div>
          <div>Accessibility · {check.accessibility_granted === true ? 'Granted' : check.accessibility_granted === false ? 'Missing' : 'Unverified'}</div>
          <div style={{ marginTop: space.sm, color: colors.textMuted }}>
            {!check.flag_enabled && 'The local DESKTOP_CONTROL_ENABLED setting is off. '}
            {check.accessibility_granted === false && 'Review permagentd in System Settings → Privacy & Security → Accessibility. '}
            A chat’s tools and approval rules still apply.
          </div>
        </>)}
    </div>
  </div>;
}

export function Guide({ initial, actions, choose }: {
  initial: Section; actions: QuickAction[]; choose: (action: QuickAction) => void;
}) {
  const { colors } = useTheme();
  const [section, setSection] = useState<Section>(initial);
  const { data, loading, refresh } = useSnapshot();
  const route = useCommandCenter(s => s.chatResolvedRoute);
  const voice = useCommandCenter(s => s.voiceEngine);
  const waiting = useCommandCenter(s => s.chatMessages.some(m =>
    m.tool_calls?.some(c => c.live && c.awaitingApproval && !c.approvalAnswered && c.result === undefined)));
  const voiceFailed = voice?.state === 'error' || (voice?.state === 'idle' && !!voice.error);
  const next = nextStep(actions, data, { waiting, voiceFailed, route: route?.source });
  const unavailable = Object.entries(data).filter(([, value]) => value === null)
    .map(([key]) => ({ home: 'Home', roster: 'agents', learning: 'feature history' })[key]).join(', ');
  const capabilities = data.roster?.capabilities;
  const extension = Array.isArray(capabilities) ? capabilities.find(c => c?.key === 'desktop')?.enabled : undefined;
  const row = (id: string, Icon: IconType, note: string, badge?: string) => {
    const action = actions.find(item => item.id === id);
    if (!action) return null;
    const draft = id.startsWith('draft.');
    return <Button type="button" colors={colors} size="regular" variant="bare" onClick={() => choose(action)}
      style={{ textAlign: 'left', width: '100%', height: 'auto', whiteSpace: 'normal', padding: space.md, gap: space.md }}>
      <Icon aria-hidden="true" size={17} style={{ color: colors.textMuted, flexShrink: 0 }} />
      <span style={{ flex: 1, minWidth: 0, overflowWrap: 'anywhere' }}>
        <span style={{ display: 'flex', alignItems: 'baseline', flexWrap: 'wrap', gap: space.sm }}>
          <strong>{action.title}</strong>
          {(badge || draft) && <span style={{ fontSize: textSize.caption, color: colors.accentText }}>{badge || 'Chat draft'}</span>}
        </span>
        <span style={{ display: 'block', lineHeight: 1.45, fontWeight: 400, marginTop: space.xs, color: colors.textMuted, fontSize: textSize.caption }}>{note}</span>
      </span>
    </Button>;
  };

  return <>
    <div role="group" aria-label="Explore by topic" style={{ display: 'flex', flexWrap: 'wrap', gap: space.xs }}>
      {sections.map(name => <Button key={name} type="button" colors={colors} size="small"
        variant={section === name ? 'ghostOn' : 'ghost'} aria-pressed={section === name}
        autoFocus={initial === name} onClick={() => setSection(name)}>{name}</Button>)}
    </div>
    <div key={section} style={{ flex: 1, overflowY: 'auto', overscrollBehavior: 'contain', minHeight: 0,
      color: colors.text, fontSize: textSize.small, lineHeight: 1.5, overflowWrap: 'anywhere' }}>
      {section === 'Start' && <>
        {next && (!loading || waiting || voiceFailed) && (
          <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: space.md, padding: space.md,
            borderBottom: '1px solid ' + colors.border, marginBottom: space.sm }}>
            <span style={{ flex: '1 1 220px' }}>{next.reason}</span>
            <Button type="button" colors={colors} variant="primary" onClick={() => choose(next.action)}>{next.action.title}</Button>
          </div>
        )}
        {row('draft.capabilities', FiLayers, 'Which tools are available and when will they ask for approval?')}
        {row('dashboard.today_focus', FiCheckCircle, 'See why a task comes first.')}
        {row('settings.sessions', FiClock, 'Search past chats by title or message.')}
        {row('settings.models', FiSettings, route?.model ? `Chat model · ${route.model}` : 'Check the model assigned to chat, voice and background work.')}
      </>}
      {section === 'Voice' && <>
        {row('chat', FiMic, voiceFailed ? 'Check the microphone error and retry, or continue by text.'
          : voice?.handsFree ? 'Hands-free is active. Use the mic to end the session.'
          : 'Select the mic to connect, then hold to talk or choose Hands-free.', voiceFailed ? 'Needs attention' : undefined)}
        {row('settings.agent', FiHeadphones, 'Preview voices, adjust the tone and review pronunciations.')}
        {row('record', FiMic, 'Choose a project and audio sources. Recording begins only when you press Start.')}
        {row('meetings', FiFileText, 'Review transcripts, notes and follow-ups from earlier calls.')}
        {row('draft.followup', FiEdit3, 'Prepare a follow-up with owners and dates. You choose when to send.')}
      </>}
      {section === 'Work' && <>
        {row('search', FiLayers, 'Find related projects, people, meetings, chats, memories, skills and schedules.')}
        {row('decisions', FiShield, 'Review pending decisions and proposed automations.')}
        {row('automate.create', FiClock, 'Choose an example, then check timing and retries before creating the job.')}
        {row('automate.activity', FiZap, 'Review recent runs and investigate failures.')}
        {row('projects.kanban', FiGrid, 'Inspect tasks and owners for the current project.')}
        {row('dashboard.open_commitments', FiCheckCircle, 'Find promises and follow-ups that still need attention.')}
        {row('dashboard.people_attention', FiUsers, 'See who might benefit from a check-in.')}
        {row('draft.brief', FiEdit3, 'Draft a request for three priorities using calendar and task context.')}
      </>}
      {section === 'Computer' && <>
        <ComputerCheck extension={extension} />
        {row('settings.tools', FiMonitor, 'See which extensions are enabled.')}
        {row('settings.autonomy', FiShield, 'Choose when to require confirmation.')}
        {row('settings.activity', FiClock, 'See what each tool did.')}
      </>}
      {section === 'Memory' && <>
        {row('brain', FiBookOpen, 'Inspect what was saved and search by topic.')}
        {row('agent.initiative', FiZap, 'Suggests automations for commands you often run successfully.', workerStatus(data, 'initiative'))}
        {row('agent.playbook', FiLayers, 'Uses past decisions and edits to suggest a plan. You can check the sources.', workerStatus(data, 'playbook'))}
        {row('draft.evidence', FiEdit3, 'Ask what led to a suggestion and how to correct it.')}
        {row('settings.memory', FiSettings, 'Review memory and recall preferences.')}
      </>}
      {section === 'Setup' && <>
        {row('settings.agents', FiUsers, 'Review agents, recent work and failures.')}
        {row('skills', FiBookOpen, 'Browse and manage skills.')}
        {row('settings.services', FiLayers, 'Check connections for search and other services.')}
        {row('world.mesh', FiGrid, 'Review shared model options before joining or sharing compute.')}
        {row('settings.devices', FiMonitor, 'Manage paired devices and remote access.')}
        {row('settings.privacy', FiShield, 'See which data leaves your device.')}
        {row('settings.spend', FiClock, 'Track costs and review budgets.')}
      </>}
    </div>
    <div style={{ display: 'flex', alignItems: 'center', gap: space.sm, color: colors.textMuted, fontSize: textSize.caption }}>
      <span role="status" style={{ flex: 1 }}>{loading ? 'Checking status…' : unavailable ? 'Couldn’t verify ' + unavailable + '.' : 'Based on Home, agent status and feature history.'}</span>
      <Button type="button" colors={colors} size="small" disabled={loading} onClick={refresh}><FiRefreshCw aria-hidden="true" /> Refresh</Button>
    </div>
  </>;
}
