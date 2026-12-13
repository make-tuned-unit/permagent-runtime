/**
 * The rail's one Meetings control (amendment 2026-11-23), as the SHIPPED
 * MeetingRecorder renders it over a mocked recorder: collapsed and expanded,
 * idle / live / paused, and with the library open. Ids are prefixed `rail-`.
 */
import { useEffect } from 'react';
import { useCommandCenter } from '../src/lib/store';
import { resetCallOfferStore } from '../src/lib/callOfferStore';
import { MeetingRecorder, type DictationSource } from '../src/components/voice/MeetingRecorder';
import { ProjectBackdrop, Shell } from './Shell';
import { REC, base } from './real';
import type { Screen } from './screens';

const cache = new Map<string, DictationSource>();
function source(key: string, over: Record<string, unknown>): DictationSource {
  if (!cache.has(key)) { const v = base(over); cache.set(key, (() => v) as unknown as DictationSource); }
  return cache.get(key)!;
}

type Kind = 'idle' | 'live' | 'paused';
const OVER: Record<Kind, Record<string, unknown>> = {
  idle: { state: 'idle', elapsedSeconds: 0, meetingTitle: '', attendees: [] },
  live: { ...REC },
  paused: { ...REC, state: 'paused' },
};

function RailScene({ kind, collapsed, library }: { kind: Kind; collapsed: boolean; library: boolean }) {
  useEffect(() => {
    resetCallOfferStore({ enabled: true, offerSeen: true, never: [] });
    useCommandCenter.setState({ currentProjectId: 'acme', chatDockOpen: false, activePanel: library ? 'meetings' : 'projects' } as never);
  }, [library]);
  const recorder = <MeetingRecorder open={!collapsed} dictation={source(`${kind}`, OVER[kind])} />;
  return <Shell at={library ? 'meetings' : 'projects'} collapsed={collapsed} recordSlot={recorder}><ProjectBackdrop /></Shell>;
}

const R = (name: string, kind: Kind, collapsed: boolean, library = false): Screen => ({ name, render: () => <RailScene kind={kind} collapsed={collapsed} library={library} /> });

export const BUILT_RAIL: Record<string, Screen> = {
  'rail-collapsed-idle': R('Rail: collapsed, idle', 'idle', true),
  'rail-collapsed-live': R('Rail: collapsed, live', 'live', true),
  'rail-collapsed-paused': R('Rail: collapsed, paused', 'paused', true),
  'rail-expanded-idle': R('Rail: expanded, idle', 'idle', false),
  'rail-expanded-live': R('Rail: expanded, live', 'live', false),
  'rail-library-open': R('Rail: expanded, library open', 'idle', false, true),
  'rail-library-open-collapsed': R('Rail: collapsed, library open', 'idle', true, true),
};
