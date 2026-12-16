import { create } from 'zustand';

/** Navigation only. No recording, permission request, job, write or model call. */
export const PROJECT_LENSES = ['overview', 'details', 'kanban'] as const;
/** Direct project destinations. `notes` is a collection inside Details → Knowledge. */
export const PROJECT_SECTIONS = [...PROJECT_LENSES, 'notes'] as const;
export const WORLD_PLACE_IDS = ['commons', 'gallery', 'maker', 'council_garden', 'observatory_garden', 'mesh', 'conservatory'] as const;
/** Bundled code cards plus daemon built-in manifests; never arbitrary skill cards. */
export const HOME_CARD_TYPES = [
  'decisions',
  'stats',
  'in_flight',
  'recent',
  'timeline',
  'todos',
  'growth_results',
  'council',
  'calendar',
  'today_focus',
  'overnight_digest',
  'fleet_kpis',
  'stalled_pattern',
  'project_health_grid',
  'system_stats',
  'weather',
  'henry_status',
  'job_health',
  'finance_summary',
  'finance_watchlist',
  'cost_vs_outcome',
  'people_attention',
  'open_commitments',
  'recent_meetings',
  'week_headline',
  'week_small_multiples',
  'memory_growth',
  'on_this_week',
] as const;
export type HomeFocusRequest = { section: 'overview' | typeof HOME_CARD_TYPES[number] };
export function isHomeSection(section: string): section is HomeFocusRequest['section'] {
  return section === 'overview' || (HOME_CARD_TYPES as readonly string[]).includes(section);
}
export type ProjectLensRequest = { projectId: string; lens: typeof PROJECT_LENSES[number] };
export type ProjectNotesRequest = { projectId: string };
export type WorldPlaceRequest = { placeId: typeof WORLD_PLACE_IDS[number] };
export const AUTOMATE_AREAS = ['automations', 'create', 'activity', 'skills'] as const;
export type AutomateAreaRequest = { area: typeof AUTOMATE_AREAS[number]; jobId?: string };
export const FINANCE_AREAS = ['household', 'holdings', 'research'] as const;
export type FinanceAreaRequest = { area: typeof FINANCE_AREAS[number] };
type RecordOpenRequest = object;

export const useAppNavigationRequests = create<{
  projectLens: ProjectLensRequest | null;
  projectNotes: ProjectNotesRequest | null;
  worldPlace: WorldPlaceRequest | null;
  recordOpen: RecordOpenRequest | null;
  homeFocus: HomeFocusRequest | null;
  automateArea: AutomateAreaRequest | null;
  financeArea: FinanceAreaRequest | null;
}>(() => ({ projectLens: null, projectNotes: null, worldPlace: null, recordOpen: null, homeFocus: null, automateArea: null, financeArea: null }));

export function requestProjectLens(projectId: string, lens: string): boolean {
  if (!projectId.trim() || !(PROJECT_LENSES as readonly string[]).includes(lens)) return false;
  useAppNavigationRequests.setState({
    projectLens: { projectId, lens: lens as ProjectLensRequest['lens'] },
    projectNotes: null,
  });
  return true;
}
/** Navigate to the Notes collection without pretending a specific note was selected. */
export function requestProjectNotes(projectId: string): boolean {
  if (!projectId.trim()) return false;
  // Publish the Details lens and Notes collection together. A later ordinary
  // lens request clears this nested destination in the same state update.
  useAppNavigationRequests.setState({
    projectLens: { projectId, lens: 'details' },
    projectNotes: { projectId },
  });
  return true;
}
export function requestWorldPlace(placeId: string): boolean {
  if (!(WORLD_PLACE_IDS as readonly string[]).includes(placeId)) return false;
  useAppNavigationRequests.setState({ worldPlace: { placeId: placeId as WorldPlaceRequest['placeId'] } });
  return true;
}
export function requestHomeFocus(section: string): boolean {
  if (!isHomeSection(section)) return false;
  useAppNavigationRequests.setState({ homeFocus: { section } });
  return true;
}
export function requestAutomateArea(area: string, jobId?: string): boolean {
  if (jobId !== undefined && (area !== 'automations' || !jobId.trim())) return false;
  if (!(AUTOMATE_AREAS as readonly string[]).includes(area)) return false;
  useAppNavigationRequests.setState({ automateArea: { area: area as AutomateAreaRequest['area'], ...(jobId && { jobId }) } });
  return true;
}
export function requestFinanceArea(area: string): boolean {
  if (!(FINANCE_AREAS as readonly string[]).includes(area)) return false;
  useAppNavigationRequests.setState({ financeArea: { area: area as FinanceAreaRequest['area'] } });
  return true;
}
export function requestRecordOpen(): void {
  useAppNavigationRequests.setState({ recordOpen: {} });
}
/** Consume only the request this render handled; never clear a newer request. */
export function consumeNavigationRequest<K extends 'projectLens' | 'projectNotes' | 'worldPlace' | 'recordOpen' | 'homeFocus' | 'automateArea' | 'financeArea'>(
  key: K, request: ReturnType<typeof useAppNavigationRequests.getState>[K],
): void {
  useAppNavigationRequests.setState(s => s[key] === request ? { [key]: null } : {});
}
