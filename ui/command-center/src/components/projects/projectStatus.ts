/** Status -> which semantic colours carry it. Dot is the saturated mark, text the AA-safe ink. */
export function statusTone(status: string): { dot: 'success' | 'stale' | 'textDim'; text: 'successText' | 'stale' | 'textMuted'; label: string } {
  if (status === 'active') return { dot: 'success', text: 'successText', label: 'Active' };
  if (status === 'paused') return { dot: 'stale', text: 'stale', label: 'Paused' };
  return { dot: 'textDim', text: 'textMuted', label: status === 'archived' ? 'Archived' : status };
}
/** Two-letter initials for a chip. */
export function initials(name: string): string {
  const parts = name.trim().split(/\s+/).filter(Boolean);
  if (parts.length === 0) return '?';
  return ((parts[0][0] ?? '') + (parts.length > 1 ? parts[parts.length - 1][0] : parts[0][1] ?? '')).toUpperCase();
}
