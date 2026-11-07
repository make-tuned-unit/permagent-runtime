/**
 * Coding harnesses a growth Action can be sent to, and the Build → Projects
 * dropdown launches.
 *
 * Command strings are the same literals ProjectChip.tsx hands to `onLaunch`
 * (the desktop crate greps those literals — keep this list in lockstep).
 *
 * Order is the ranking goal dispatch uses: subscription CLIs first ($0 at the
 * margin), then the metered Permagent harness.
 *
 * 2026-11-06 (flow-tests Area 3 B1): the Permagent copy used to promise
 * "routed cheap models" while the run silently started on a paid fallback.
 * The static tooltip now only states the cost policy; the model it starts on,
 * its price and whether it is the user's choice come from the daemon
 * (`build/harnessRoute.ts`) and are appended by `launchTooltip`.
 */
export const CODING_AGENTS = [
  {
    id: 'claude',
    label: 'Claude',
    command: 'claude',
    costTier: 'subscription',
    tooltip:
      'Claude Code — subscription, $0 extra at the margin. Prefer this over the Anthropic API for coding.',
  },
  {
    id: 'codex',
    label: 'Codex',
    command: 'codex',
    costTier: 'subscription',
    tooltip:
      'Codex — subscription, $0 extra at the margin. Prefer this over a metered OpenAI key for coding.',
  },
  {
    id: 'cursor',
    label: 'Cursor',
    command: 'cursor-agent',
    costTier: 'subscription',
    tooltip:
      'Cursor CLI — subscription, $0 extra at the margin. Install with: curl https://cursor.com/install -fsS | bash',
  },
  {
    id: 'permagent',
    label: 'Permagent',
    command: 'permagent run --recipe permagent-coding --interactive',
    costTier: 'cheap_api',
    tooltip:
      'Permagent harness — metered API models, for per-role spend control or when no subscription CLI is installed. Not cheaper than Claude/Codex if you already pay for those.',
  },
] as const;

export type CodingAgentId = (typeof CODING_AGENTS)[number]['id'];

export type CodingAgent = (typeof CODING_AGENTS)[number];

export function codingAgentById(id: string): CodingAgent | undefined {
  return CODING_AGENTS.find((agent) => agent.id === id);
}

export function codingAgentByCommand(command: string): CodingAgent | undefined {
  return CODING_AGENTS.find((agent) => agent.command === command);
}

const NO_ROOT = 'Add a root path to launch a terminal here.';

/** Tooltip on a Projects launch button. Root-path gate wins; otherwise the cost
 *  policy, plus — for the metered harness, when the daemon has said — the
 *  model it starts on (`harnessLaunchDetail`, 2026-11-06 Area 3 B1). */
export function launchTooltip(command: string, hasRoot: boolean, harnessDetail?: string | null): string {
  if (!hasRoot) return NO_ROOT;
  const agent = codingAgentByCommand(command);
  if (!agent) return NO_ROOT;
  if (agent.costTier !== 'subscription' && harnessDetail) return `${agent.tooltip} ${harnessDetail}`;
  return agent.tooltip;
}

/** Grow's Send-to-agent select: subscription CLIs read as $0 extra, harness as routed. */
export function codingAgentSelectLabel(agent: CodingAgent): string {
  return agent.costTier === 'subscription'
    ? `${agent.label} · $0 extra`
    : `${agent.label} · metered`;
}

export const SUBSCRIPTION_FIRST_HINT =
  'Claude / Codex / Cursor first if you have a subscription — they cost nothing extra. Permagent bills per token on the model shown below.';
