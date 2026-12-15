import { dispatchNavigate } from '../../hooks/useAppNavigate';
import { requestRecordOpen, type HomeFocusRequest, type FinanceAreaRequest, type AutomateAreaRequest, type WorldPlaceRequest, type PROJECT_SECTIONS } from '../../lib/appNavigationRequests';
import { askAbout } from '../../lib/askAria';
import { layoutHasTool, useCommandCenter, type ToolType, type WorkspaceState } from '../../lib/store';
import { panelForSection, type SettingsSectionKey } from '../settings/sections';

export type GuideEntry = 'Start' | 'Computer' | 'Memory' | 'Search';
export interface QuickAction {
  id: string;
  title: string;
  source: string;
  keywords: string;
  run: (showGuide?: (section: GuideEntry) => void) => boolean;
}

const workspaceTerms: Record<ToolType, string> = {
  dashboard: 'home dashboard today summary overview briefing',
  build: 'build browser terminal shell code repository coding harness developer',
  automate: 'automate automations scheduled jobs recurring workflows triggers routines',
  memory: 'brain memories knowledge graph recall saved sources search',
  people: 'people contacts relationships directory follow up person',
  projects: 'projects goals documents board kanban notes tasks',
  world: 'world solar forum agents team habitat',
  grow: 'grow growth marketing campaign experiments',
  finance: 'finance money markets investing',
  terminal: 'terminal shell command line',
  browser: 'browser web tabs', skills: 'skills', chat: 'chat', trace: 'trace events',
};

type SectionMap = {
  dashboard: HomeFocusRequest['section'];
  projects: typeof PROJECT_SECTIONS[number];
  world: WorldPlaceRequest['placeId'];
  automate: AutomateAreaRequest['area'];
  finance: FinanceAreaRequest['area'];
};

/** Build from the actual layout. Queries and drafts never go to a search service. */
export function quickActions(workspaces: WorkspaceState[], projectId: string | null, detached: boolean) {
  const results: QuickAction[] = [];
  const add = (id: string, title: string, source: string, keywords: string, run: QuickAction['run']) =>
    results.push({ id, title, source, keywords, run });
  const host = (tool: ToolType) => workspaces.find(w => layoutHasTool(w.layoutJson, tool));
  function jump<T extends keyof SectionMap>(tool: T, section: SectionMap[T], title: string, keywords: string) {
    const ws = host(tool);
    if (!ws || (tool === 'projects' && !projectId)) return;
    add(tool + '.' + section, title, ws.name, keywords, () => {
      if (tool === 'projects' && useCommandCenter.getState().currentProjectId !== projectId) return false;
      return dispatchNavigate({ tool_type: tool, section,
        state: tool === 'projects' && projectId ? { project_id: projectId } : undefined });
    });
  }
  function settings(section: SettingsSectionKey, title: string, keywords: string) {
    const source = panelForSection(section) === 'history' ? 'History' : 'Settings';
    add('settings.' + section, title, source, keywords,
      () => dispatchNavigate({ panel_type: 'overlay', tool_type: 'settings', section }));
  }

  add('chat', 'Open chat', 'Assistant', 'ask conversation talk voice message', () => {
    useCommandCenter.getState().openChatDock();
    return true;
  });
  function guide(id: string, section: GuideEntry, title: string, keywords: string) {
    add(id, title, 'Guide', keywords, show => {
      if (!show) return false;
      show(section);
      return true;
    });
  }
  add('search', 'Search work', 'Workspace', 'find across sources lookup', show => {
    if (!show) return false;
    show('Search');
    return true;
  });
  guide('guide', 'Start', 'Workspace guide', 'self knowledge capabilities explore what I can do what can you do help get started next steps');
  guide('computer', 'Computer', 'Check computer use', 'desktop control mac accessibility permission setup status');
  guide('memory', 'Memory', 'Memory and intuition', 'explain personalization suggestions how you learn');
  if (host('dashboard')) add('decisions', 'Review approvals', host('dashboard')!.name,
    'pending decisions inbox permission requests', () => useCommandCenter.getState().openDecisionInbox());
  jump('automate', 'create', 'New automation', 'create automate recurring task job schedule reminder workflow');
  jump('automate', 'activity', 'Automation activity', 'run history failures results background jobs');
  jump('automate', 'automations', 'Manage automations', 'schedule recurring pause jobs drafts');
  jump('automate', 'skills', 'Automation skills', 'saved learned installed tools');
  jump('projects', 'kanban', 'Current project board', 'kanban cards tasks goals progress');
  jump('projects', 'notes', 'Current project notes', 'notes minutes write meeting');
  const brain = host('memory');
  if (brain) add('brain', 'Explore memories', brain.name, 'remember saved knowledge graph sources',
    () => dispatchNavigate({ tool_type: 'memory' }));
  add('record', 'Open meeting recorder', 'Meetings', 'record audio microphone call capture transcription setup',
    () => { requestRecordOpen(); return true; });
  add('meetings', 'Find a past meeting', 'Meetings', 'library recording transcript summary minutes actions',
    () => dispatchNavigate({ panel_type: 'overlay', tool_type: 'meetings' }));
  jump('world', 'mesh', 'Mesh · Agora gate', 'share a shared model split wi fi distributed inference coworker group verified room wifi cluster computer peer passport blockchain');
  settings('sessions', 'Resume a conversation', 'previous chats sessions search history');
  add('skills', 'Browse skills', 'Skills', 'teach capabilities install library',
    () => dispatchNavigate({ panel_type: 'overlay', tool_type: 'skills' }));
  settings('models', 'Choose models', 'chat voice harness local download ai inference routing providers');
  for (const ws of workspaces) {
    const terms = (Object.keys(workspaceTerms) as ToolType[]).filter(t => layoutHasTool(ws.layoutJson, t));
    add('workspace.' + ws.id, ws.name, 'Workspace', terms.map(t => workspaceTerms[t]).join(' '), () => {
      const state = useCommandCenter.getState();
      if (!state.workspaces.some(w => w.id === ws.id)) return false;
      state.switchWorkspace(ws.id);
      state.setActivePanel('chat');
      return true;
    });
  }
  jump('projects', 'details', 'Current project documents', 'files resources details');
  jump('dashboard', 'today_focus', 'Today’s focus', 'priorities what matters today');
  jump('dashboard', 'todos', 'Review to-dos', 'todos tasks due checklist');
  jump('dashboard', 'calendar', 'Check calendar', 'agenda schedule upcoming events');
  jump('dashboard', 'in_flight', 'Work in progress', 'running agents active background jobs');
  jump('dashboard', 'overnight_digest', 'Overnight digest', 'morning briefing updates');
  jump('dashboard', 'open_commitments', 'Open commitments', 'follow up promises');
  jump('dashboard', 'people_attention', 'People to follow up with', 'quiet contacts relationships');
  jump('dashboard', 'recent_meetings', 'Recent meetings', 'recap notes transcripts');
  jump('dashboard', 'job_health', 'Check job health', 'failed overdue schedules automation');
  jump('dashboard', 'stalled_pattern', 'Find stalled work', 'stuck patterns blockers');
  jump('world', 'commons', 'Arrival table', 'meet collaborators sit together agents');
  jump('world', 'gallery', 'Garden archive', 'memories');
  jump('world', 'maker', 'Maker workshop', 'build creation');
  jump('world', 'council_garden', 'Observatory', 'council');
  jump('world', 'conservatory', 'Conservatory', 'explore');
  jump('finance', 'household', 'Household finances', 'budget expenses accounts money');
  jump('finance', 'holdings', 'Review holdings', 'investments portfolio assets');
  jump('finance', 'research', 'Market research', 'stocks watchlist');
  settings('inbox', 'Find downloads', 'files inbox artifacts exports');
  settings('activity', 'Inspect agent activity', 'logs trace events tools what happened');
  settings('spend', 'Review spending', 'token usage costs budget price bills');
  settings('agent', 'Agent persona and voice', 'name identity personality voice chat microphone speech');
  for (const [id, title, keywords] of [
    ['initiative', 'Initiative · repeated tasks', 'intuition proactive recurring commands suggestions automation patterns'],
    ['playbook', 'Decision Playbook', 'intuition learn from choices memory preferences roadmap planning hints'],
  ]) {
    add('agent.' + id, title, 'Settings · Agents', keywords, () => {
      const s = useCommandCenter.getState();
      s.dismissInAppBrowser();
      s.openAgentSettings(id);
      return useCommandCenter.getState().pendingAgentFocus === id;
    });
  }
  settings('preferences', 'Preferences', 'startup launch behavior');
  settings('memory', 'Memory settings', 'retention remember recall');
  settings('autonomy', 'Autonomy and approvals', 'permissions safety confirmation');
  settings('agents', 'Manage agents', 'team roster specialists');
  settings('tools', 'Manage tools', 'extensions mcp integrations desktop control computer use');
  settings('keys', 'API keys', 'provider credentials');
  settings('devices', 'Connected devices', 'pair phone remote access');
  settings('services', 'Connected services', 'search sources connections');
  settings('appearance', 'Appearance', 'theme dark light contrast text size motion density');
  settings('shortcuts', 'Keyboard shortcuts', 'hotkeys commands keys');
  settings('privacy', 'Privacy and data', 'sovereignty storage');
  // A detached chat owns its own composer. Never insert into a hidden draft.
  if (!detached) {
    for (const [id, title, prompt] of [
      ['capabilities', 'What can you do here?', 'What tools can you use here? Give three examples and tell me what needs my approval. Flag anything disabled or uncertain. Leave my workspace unchanged.'],
      ['evidence', 'Explain a suggestion', 'Ask which suggestion I mean. What did you base it on? Separate what I told you from what you inferred. Tell me how to correct the memory without changing it.'],
      ['brief', 'Plan my day', 'Review my calendar, open commitments and due tasks. Suggest three priorities and flag any conflicts.'],
      ['followup', 'Draft meeting follow-up', 'Ask me which meeting, then draft a follow-up with decisions, owners and due dates. Leave it unsent.'],
      ['review', 'Review code changes', 'Review my current changes for regressions and missing tests. Ask which repository if unclear. Report findings with file references before making edits.'],
      ['research', 'Compare sources', 'Help me research a question. Ask for the topic first, then compare primary sources, cite them and flag disagreements.'],
    ]) {
      add('draft.' + id, title, 'Chat draft', 'ask prompt ' + prompt, () => {
        if (useCommandCenter.getState().chatWindowOpen) return false;
        askAbout(prompt);
        return true;
      });
    }
  }
  return results;
}

const normalize = (value: string) => value.normalize('NFD').replace(/\p{M}/gu, '')
  .toLowerCase().replace(/[^\p{L}\p{N}]+/gu, ' ').trim();

export function findActions(actions: QuickAction[], query: string): QuickAction[] {
  const phrase = normalize(query);
  if (!phrase) return actions;
  const words = phrase.split(' ').filter(word => !['a', 'an', 'the', 'my', 'to', 'open'].includes(word));
  const terms = words.length ? words : [phrase];
  return actions.flatMap(action => {
    const title = normalize(action.title);
    const all = normalize([title, action.source, action.keywords].join(' '));
    if (!terms.every(t => all.includes(t))) return [];
    const score = title === phrase ? 100 : title.startsWith(phrase) ? 60 : title.includes(phrase) ? 40
      : terms.reduce((sum, word) => sum + (title.includes(word) ? 5 : all.split(' ').includes(word) ? 2 : 1), 0);
    return [{ action, score }];
  }).sort((a, b) => b.score - a.score).map(match => match.action);
}
