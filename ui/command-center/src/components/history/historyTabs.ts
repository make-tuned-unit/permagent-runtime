import { FiActivity, FiClock, FiDollarSign, FiInbox } from 'react-icons/fi';

/** The four records, in the order they are shown. */
export const HISTORY_TABS = [
  {
    key: 'sessions', label: 'Sessions', icon: FiClock,
    sub: 'Reopen a past conversation, or rename and delete old ones.',
  },
  {
    key: 'inbox', label: 'Downloads', icon: FiInbox,
    sub: 'Files from the in-app browser land here. You choose where they go.',
  },
  {
    key: 'activity', label: 'Activity', icon: FiActivity,
    sub: "The runtime's latest events, live: tool calls, workers, navigations.",
  },
  {
    key: 'spend', label: 'Spend', icon: FiDollarSign,
    sub: 'What you have spent, per project and per session, plus your caps.',
  },
] as const;

export type HistoryTabKey = (typeof HISTORY_TABS)[number]['key'];

export const HISTORY_TAB_KEYS: readonly string[] = HISTORY_TABS.map(t => t.key);

/** Is this deep-link section one of History's segments? */
export function isHistoryTab(key: string | null | undefined): key is HistoryTabKey {
  return !!key && HISTORY_TAB_KEYS.includes(key);
}
