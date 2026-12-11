export interface ModelRefreshProviderReport {
  provider: string;
  status: 'stored' | 'skipped' | 'error';
  reason?: string;
  discovered: number;
  new: number;
  unpriced: string[];
}

export interface ModelRefreshReport {
  startedAt: string;
  forced: boolean;
  pricing: 'fresh' | 'refreshed' | 'skipped' | 'failed';
  pricingError?: string;
  providers: ModelRefreshProviderReport[];
}

export interface ModelRefreshResult {
  available: boolean;
  busy?: boolean;
  report?: ModelRefreshReport;
}

export interface ModelRefreshFeedback {
  text: string;
  tone: 'muted' | 'warning';
}

/** Turn a `POST /config/models/refresh` result into a short status line for the picker. */
export function summarizeModelRefresh(result: ModelRefreshResult): ModelRefreshFeedback {
  if (!result.available) {
    return { text: 'Model updates are not available yet.', tone: 'warning' };
  }
  if (result.busy) {
    return { text: 'Already checking configured APIs…', tone: 'muted' };
  }
  const report = result.report;
  if (!report || !Array.isArray(report.providers)) {
    return { text: 'Models updated.', tone: 'muted' };
  }
  const checked = report.providers.filter(p => p.status === 'stored').length;
  const added = report.providers.reduce((sum, p) => sum + (p.status === 'stored' ? p.new : 0), 0);
  const errors = report.providers.filter(p => p.status === 'error').length;
  const apiWord = (n: number) => `${n} API${n === 1 ? '' : 's'}`;
  const modelWord = (n: number) => `${n} new model${n === 1 ? '' : 's'}`;

  if (added > 0 && errors > 0) {
    return { text: `Added ${modelWord(added)} · ${apiWord(errors)} failed.`, tone: 'warning' };
  }
  if (added > 0) {
    return { text: `Added ${modelWord(added)} from ${apiWord(checked)}.`, tone: 'muted' };
  }
  if (checked > 0 && errors > 0) {
    return { text: `Checked ${apiWord(checked)} · ${apiWord(errors)} failed.`, tone: 'warning' };
  }
  if (checked > 0) {
    return { text: `Up to date (${apiWord(checked)} checked).`, tone: 'muted' };
  }
  if (errors > 0) {
    return { text: `Couldn't reach ${apiWord(errors)}.`, tone: 'warning' };
  }
  return { text: 'Up to date.', tone: 'muted' };
}
