import { createContext, useContext } from 'react';

/** Per-workspace foreground state shared with tools that remain mounted while hidden. */
export const WorkspaceVisible = createContext(true);

export function useWorkspaceVisible(): boolean {
  return useContext(WorkspaceVisible);
}
