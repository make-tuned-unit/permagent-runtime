import { dispatchNavigate } from '../../hooks/useAppNavigate';
import { api, apiFetch } from '../../lib/api';
import { requestAutomateArea } from '../../lib/appNavigationRequests';
import { readWithDeadline } from '../../lib/readWithDeadline';
import { layoutHasTool, useCommandCenter, type ToolType, type WorkspaceState } from '../../lib/store';
import type { Project } from '../projects/types';

export const sources = ['Projects', 'People', 'Meetings', 'Chat', 'Memory', 'Skills', 'Automations'] as const;
export type Source = typeof sources[number];
export type Hit = { id: string; title: string; detail?: string; noteId?: string | null };
export type Group = { source: Source; hits: Hit[]; failed?: boolean; more?: boolean };

export function availableSources(workspaces: WorkspaceState[], detached: boolean) {
  const has = (tool: ToolType) => workspaces.some(w => layoutHasTool(w.layoutJson, tool));
  return sources.filter(source => {
    switch (source) {
      case 'Projects': return has('projects');
      case 'People': return has('people');
      case 'Automations': return has('automate');
      case 'Memory': return has('memory');
      case 'Chat': return !detached;
      default: return true;
    }
  });
}

type Job = { id: string; display_name?: string; description?: string; paused: boolean; currently_running: boolean; requires_approval?: boolean; held?: boolean };
type Person = { entity_uuid: string; display_name: string; role?: string; company?: string };
function rows<T>(data: unknown): T[] {
  if (!Array.isArray(data)) throw new Error('Invalid list');
  return data;
}

function clean(text: unknown) {
  return typeof text === 'string' ? text.replace(/[\u200b\u202a-\u202e\u2066-\u2069]/g, '').replace(/\s+/g, ' ').trim() : '';
}

const fold = (s: string) => s.normalize('NFD').replace(/\p{M}/gu, '').toLowerCase();

async function lookup(source: Source, q: string, signal: AbortSignal): Promise<Hit[]> {
  const terms = fold(q).split(/\s+/);
  function matches(...fields: unknown[]) {
    const text = fold(fields.map(clean).join(' '));
    return terms.every(word => text.includes(word));
  }
  switch (source) {
    case 'Projects': {
      const list = rows<Project>(await apiFetch('/api/projects', { signal }));
      return list.filter(p => matches(p.name, p.slug, p.description, Array.isArray(p.tags) && p.tags.join(' ')))
        .map(p => ({ id: p.id, title: p.name, detail: p.description || p.slug }));
    }
    case 'People':
      return rows<Person>(await api.searchPeople(q, 24, signal))
        .map(p => ({ id: p.entity_uuid, title: p.display_name, detail: [p.role, p.company].map(clean).filter(Boolean).join(' · ') }));
    case 'Meetings': {
      const data = await api.listMeetings({ q, limit: 24 }, signal);
      return data.meetings.map(m => ({ id: m.id, title: m.title || 'Untitled meeting', detail: m.projectName ?? undefined, noteId: m.noteId }));
    }
    case 'Chat':
    case 'Memory': {
      const filter = source === 'Chat' ? 'chat' : 'memory';
      const data = await api.searchBrain({ q, source: filter, limit: 48 }, signal);
      if (data.query !== q) throw new Error('Mismatched query');
      return data.results.filter(hit => hit.source === filter)
        .map(hit => ({ id: filter === 'chat' ? hit.session_id ?? '' : hit.id, title: hit.preview }));
    }
    case 'Skills':
      return (await api.getSkills(signal)).filter(s => matches(s.name, s.description, s.toolUsed))
        .map(s => ({ id: s.id, title: s.name, detail: s.description }));
    case 'Automations': {
      const data = await apiFetch<{ jobs: Job[] }>('/schedule/list', { signal });
      return data.jobs.filter(job => matches(job.id, job.display_name, job.description))
        .map(job => ({ id: job.id, title: job.display_name || job.id,
          detail: job.currently_running ? 'Running' : job.requires_approval ? 'Needs approval' : job.paused ? 'Paused' : job.held ? 'Not scheduled' : 'Scheduled' }));
    }
  }
}

/** Separate chat and memory reads so one can still answer if the other fails.
 * Keep the UI responsive on large libraries and never queue another read after cancellation. */
export async function searchWork(
  q: string, selected: Source[], signal: AbortSignal, publish: (group: Group) => void,
  limit = selected.length === 1 ? 20 : 5,
) {
  const queue = [...selected];
  async function worker() {
    while (!signal.aborted) {
      const source = queue.shift();
      if (!source) return;
      let group: Group;
      try {
        const results = await readWithDeadline(s => lookup(source, q, s), 6000, signal);
        const seen = new Set<string>();
        const hits: Hit[] = [];
        let more = false;
        for (const item of results) {
          const title = clean(item.title);
          if (!clean(item.id) || !title || seen.has(item.id)) continue;
          if (hits.length === limit) { more = true; break; }
          seen.add(item.id);
          hits.push({ ...item, title: title.length > 600 ? title.slice(0, 599) + '…' : title,
            detail: clean(item.detail).slice(0, 160) });
        }
        group = { source, hits, more };
      } catch {
        group = { source, hits: [], failed: true };
      }
      if (!signal.aborted) publish(group);
    }
  }
  await Promise.all([worker(), worker()]);
}

/** Only open existing views. A search result never executes a skill, job or message. */
export function openHit(source: Source, hit: Hit): string | null {
  const s = useCommandCenter.getState();
  const unavailable = 'This destination is no longer available. Try searching again.';
  if (!availableSources(s.workspaces, s.chatWindowOpen).includes(source)) return unavailable;
  switch (source) {
    case 'Projects':
      return dispatchNavigate({ tool_type: 'projects', section: 'overview', state: { project_id: hit.id } }) ? null : unavailable;
    case 'People':
      return dispatchNavigate({ tool_type: 'people', state: { entity_uuid: hit.id } }) ? null : unavailable;
    case 'Automations':
      if (!dispatchNavigate({ tool_type: 'automate' })) return unavailable;
      requestAutomateArea('automations', hit.id);
      break;
    case 'Chat': {
      if (hit.id !== s.chatSessionId) {
        const voice = s.voiceEngine;
        if (voice && (voice.handsFree || !['idle', 'error'].includes(voice.state))) return 'Finish voice chat before opening another conversation.';
        if (s.isStreaming || s.hasPendingChatDraftSubmission(s.chatSessionId)) return 'Wait for the current message to finish before switching chats.';
        void s.switchToSession(hit.id);
      }
      s.dismissInAppBrowser();
      s.setActivePanel('chat');
      s.openChatDock();
      break;
    }
    case 'Memory':
      s.dismissInAppBrowser();
      s.focusBrainMemory({ id: hit.id, preview: { text: hit.title } });
      break;
    case 'Skills':
      s.dismissInAppBrowser();
      s.setSelectedSkillId(hit.id);
      s.setActivePanel('skills');
      break;
    case 'Meetings':
      s.dismissInAppBrowser();
      s.openMeeting(hit.id, hit.noteId, hit.title);
      break;
  }
  return null;
}
