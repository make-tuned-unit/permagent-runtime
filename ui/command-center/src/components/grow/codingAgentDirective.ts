/**
 * Turn a growth Action into a prompt a coding agent can actually run.
 *
 * Copy used to dump `action.artifact` raw. For SEO that is often a drafted
 * blog post — no repo, no path, no "what this is" — so pasting it into Claude
 * or Cursor produces a post sitting in chat, not a file in the tree. Every
 * copy/send path goes through here so the agent always gets: what the action
 * is, why, where it belongs, the deliverable, and how to signal done.
 */

export const GROW_ACTION_DONE_PREFIX = 'GROW_ACTION_DONE';

export interface DirectiveAction {
  evidenceStatus?: string;
  actionMode?: string;
  title: string;
  recommendation: string;
  evidence?: string;
  steps?: string[];
  artifactKind?: string;
  artifact?: string | null;
  category?: string;
  targetMetric?: string | null;
  targetDir?: string | null;
  identity?: {
    id?: string | null;
    targetMetric?: string | null;
    targetDir?: string | null;
    /** When the action was suggested. */
    createdAt?: string | null;
    /** The analytics window it was drawn from, when the review recorded one. */
    dataWindow?: { start: string; end: string; dataThrough?: string | null } | null;
  } | null;
}

/** `2026-11-09`, the UTC day of an RFC-3339 instant, or `null`. ISO rather than
 *  "Nov 9" because a coding agent reads this with no calendar context, and a
 *  date without a year is exactly how August figures passed as current. */
function isoDay(iso: string | null | undefined): string | null {
  if (!iso) return null;
  const at = new Date(iso);
  return Number.isNaN(at.getTime()) ? null : at.toISOString().slice(0, 10);
}

/** The line that dates the evidence. A coding agent was handed August figures
 *  as if they were current; this says how old they are and asks for a check. */
export function evidenceWindowLine(identity: DirectiveAction['identity']): string | null {
  const check = 'Check these figures are still current before acting on them.';
  const suggested = isoDay(identity?.createdAt);
  const window = identity?.dataWindow ?? null;
  const start = isoDay(window?.start);
  const end = isoDay(window?.dataThrough ?? window?.end);
  if (start && end) {
    return `Evidence window: ${start} to ${end} (UTC)${suggested ? `, suggested ${suggested}` : ''}. ${check}`;
  }
  if (suggested) {
    return `Evidence date: suggested ${suggested}; the data window was not recorded. ${check}`;
  }
  return null;
}

export function codingAgentDirective(args: {
  projectName: string;
  projectRoot?: string | null;
  /** The project's Permagent slug. Without it a harness coordinator guessed
   *  and passed the repo path where its project tools wanted the slug. */
  projectSlug?: string | null;
  action: DirectiveAction;
}): string {
  const { projectName, projectRoot, projectSlug, action } = args;
  if (action.evidenceStatus !== 'verified') {
    return [
      `Unverified Grow action for "${projectName}".`,
      'This suggestion has not been checked against the source (no structured evidence receipt) and must not be implemented automatically.',
      'Review its source data and current repository before acting.',
    ].join('\n') + '\n';
  }
  if (action.actionMode === 'review_only') {
    return [
      `Read-only evidence review for "${projectName}".`,
      'Inspect only the cited analytics facts and current source files described below.',
      'Do not create, edit, delete, or deploy files. Do not treat event labels as proven semantics, visitor linkage, checkout completion, or causal outcomes.',
      '',
      '## Evidence to review',
      action.title.trim(),
      action.evidence?.trim() || 'No evidence text was retained.',
      '',
      '## Review question',
      action.recommendation.trim() || 'Confirm what the cited source and analytics facts establish.',
      ...(action.steps ?? []).map((step, index) => `${index + 1}. ${step.trim()}`),
      '',
      'Return a short read-only summary of what the cited evidence supports and what remains unknown.',
    ].join('\n') + '\n';
  }
  if (action.actionMode !== 'implementation') {
    return [
      `Grow action for "${projectName}" has no recognized execution mode.`,
      'Review its cited evidence and current project source before choosing an action.',
      'This card cannot be launched as an implementation task.',
    ].join('\n') + '\n';
  }
  const id = action.identity?.id?.trim() || null;
  const metric =
    action.identity?.targetMetric ?? action.targetMetric ?? null;
  const dir = action.identity?.targetDir ?? action.targetDir ?? null;
  const kind = (action.artifactKind || 'none').trim().toLowerCase();
  const artifact = action.artifact?.trim() || '';
  const category = action.category?.trim() || 'growth';

  const lines: string[] = [];
  lines.push(
    `You are a coding agent working in the repository for "${projectName}".`,
  );
  if (projectRoot) {
    lines.push(`Working directory: ${projectRoot}`);
  }
  if (projectSlug?.trim()) {
    lines.push(
      `Permagent project: ${projectSlug.trim()} (use this, not the path, wherever a Permagent tool asks for the project).`,
    );
  }
  lines.push(
    'Implement the growth action below in this repo. Do not stop at drafting copy in chat — write the change into the right files.',
  );
  lines.push('');
  lines.push('## Task');
  lines.push(action.title.trim() || 'Untitled growth action');
  lines.push(`Category: ${category}`);
  lines.push('');
  const dated = evidenceWindowLine(action.identity);
  if (action.evidence?.trim() || dated) {
    lines.push('## Why (from this project\'s analytics)');
    if (action.evidence?.trim()) lines.push(action.evidence.trim());
    if (dated) lines.push(dated);
    lines.push('');
  }
  lines.push('## What to do');
  lines.push(action.recommendation.trim() || action.title.trim());
  lines.push('');
  const steps = (action.steps ?? []).map((s) => s.trim()).filter(Boolean);
  if (steps.length > 0) {
    lines.push('## Steps');
    steps.forEach((step, i) => lines.push(`${i + 1}. ${step}`));
    lines.push('');
  }
  lines.push('## Deliverable');
  lines.push(deliverableInstructions(kind, artifact));
  if (artifact) {
    lines.push('');
    lines.push('-----');
    lines.push(artifact);
    lines.push('-----');
  }
  lines.push('');
  if (metric && dir) {
    lines.push('## Measurement');
    lines.push(
      `After this ships, the change is measured on ${metric} going ${dir}. Do not retarget a different metric, and do not mix in unrelated analytics work.`,
    );
    lines.push('');
  }
  lines.push('## When finished');
  lines.push(
    'Reply with a short summary of the files you changed and where the work lives in the repo.',
  );
  if (id) {
    lines.push(`Your last line MUST be exactly: ${GROW_ACTION_DONE_PREFIX} ${id}`);
  }
  return lines.join('\n').trimEnd() + '\n';
}

function deliverableInstructions(kind: string, artifact: string): string {
  if (kind === 'post') {
    return [
      'The block below is copy to publish, not a finished task on its own.',
      'Find the correct place in this repo (blog/content collection, markdown in the CMS, marketing route, or the existing content folder) and add it as a real file or route.',
      'Name the file from the task title, following this project\'s conventions. If no content directory exists, create one that matches neighbouring files and say where you put it.',
      artifact
        ? 'Do not rewrite the copy unless a factual or house-style fix is required.'
        : 'Draft the copy in the product\'s voice, then write it to that path.',
    ].join(' ');
  }
  if (kind === 'prompt' && artifact) {
    return 'Follow the instruction in the block below. Name concrete files, routes, and tags. The dashboard is not available to you, so treat the block as the full brief.';
  }
  if (artifact) {
    return 'Use the block below as the brief for the change.';
  }
  return 'There is no separate artifact. Implement the change described above, in the files this repo already uses for that kind of work.';
}

/**
 * Step 1 of a two-step action: a prompt for the tracking alone.
 *
 * Deliberately NOT built on `codingAgentDirective`: that one carries the
 * action's title, recommendation, steps and artifact — the change itself —
 * and an agent shown the change is an agent that may make it. A change that
 * ships with its tracking has no before-reading, which is the one thing step 1
 * exists to prevent. So this carries only the server's tracking brief
 * (`two_step::instrument_prompt`) and how to signal done.
 */
export function instrumentationDirective(args: {
  projectName: string;
  projectRoot?: string | null;
  projectSlug?: string | null;
  action: DirectiveAction;
  /** The server's step-1 brief. */
  prompt: string;
  events: string[];
}): string {
  const { projectName, projectRoot, projectSlug, action, prompt, events } = args;
  const id = action.identity?.id?.trim() || null;
  const lines: string[] = [];
  lines.push(`You are a coding agent working in the repository for "${projectName}".`);
  if (projectRoot) lines.push(`Working directory: ${projectRoot}`);
  if (projectSlug?.trim()) {
    lines.push(
      `Permagent project: ${projectSlug.trim()} (use this, not the path, wherever a Permagent tool asks for the project).`,
    );
  }
  lines.push(
    'This is a measurement-only task: add the tracking events below and change nothing else about what the product does.',
  );
  lines.push('');
  lines.push('## Task');
  lines.push(`Step 1 of 2: add tracking for ${events.map((e) => `\`${e}\``).join(', ') || 'the events below'}`);
  lines.push('Category: measurement');
  lines.push('');
  lines.push('## Brief');
  lines.push('-----');
  lines.push(prompt.trim());
  lines.push('-----');
  lines.push('');
  lines.push('## When finished');
  lines.push('Reply with a short summary of the files you changed and where each event fires.');
  if (id) {
    lines.push(`Your last line MUST be exactly: ${GROW_ACTION_DONE_PREFIX} ${id}`);
  }
  return lines.join('\n').trimEnd() + '\n';
}
